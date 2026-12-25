use std::{
    ffi::c_void,
    mem::MaybeUninit,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::Arc,
};

use color_eyre::eyre::{Result, WrapErr, ensure};
use cudarc::driver::{CudaStream, result::memcpy_dtoh_sync, sys};

fn validate_mapped_size(mapped_size: usize, granularity: usize) -> Result<()> {
    ensure!(
        mapped_size > 0 && granularity > 0 && mapped_size.is_multiple_of(granularity),
        "GPU mapping size {mapped_size} must be a positive multiple of {granularity} bytes"
    );
    Ok(())
}

fn validate_mapping(handle: sys::CUmemGenericAllocationHandle, mapped_size: usize) -> Result<()> {
    let mut properties = MaybeUninit::zeroed();
    unsafe {
        sys::cuMemGetAllocationPropertiesFromHandle(properties.as_mut_ptr(), handle).result()
    }
    .wrap_err("query GPU allocation properties")?;
    let mut granularity = 0;
    unsafe {
        sys::cuMemGetAllocationGranularity(
            &mut granularity,
            properties.as_ptr(),
            sys::CUmemAllocationGranularity_flags::CU_MEM_ALLOC_GRANULARITY_MINIMUM,
        )
        .result()
    }
    .wrap_err("query GPU allocation granularity")?;
    validate_mapped_size(mapped_size, granularity)
}

/// Export the caller's CUDA allocation without taking ownership or changing access rights.
/// The descriptor exposes the entire allocation, including padding.
///
/// # Safety
/// Keep the allocation context current and `handle` valid for this call.
/// `mapped_size` must equal the allocation's full capacity in bytes, including padding.
/// Initialize the entire allocation and synchronize all writes before export.
/// Prevent further writes until all peers have finished reading and can no longer
/// import the allocation.
pub(super) unsafe fn export_fd(
    handle: sys::CUmemGenericAllocationHandle,
    mapped_size: usize,
) -> Result<OwnedFd> {
    validate_mapping(handle, mapped_size)?;
    let mut fd: libc::c_int = -1;
    unsafe {
        sys::cuMemExportToShareableHandle(
            (&mut fd as *mut libc::c_int).cast(),
            handle,
            sys::CUmemAllocationHandleType::CU_MEM_HANDLE_TYPE_POSIX_FILE_DESCRIPTOR,
            0,
        )
        .result()
    }
    .wrap_err("export GPU allocation descriptor")?;
    ensure!(fd >= 0, "CUDA exported an invalid descriptor");
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // CUDA's export API has no atomic close-on-exec option.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(std::io::Error::last_os_error()).wrap_err("set GPU descriptor close-on-exec");
    }
    Ok(fd)
}

fn check_capture(stream: &CudaStream) -> Result<()> {
    ensure!(
        stream.capture_status()? == sys::CUstreamCaptureStatus::CU_STREAM_CAPTURE_STATUS_NONE,
        "GPU buffers require a stream outside CUDA graph capture"
    );
    Ok(())
}

#[derive(PartialEq)]
enum State {
    Handle,
    Reserved,
    Mapped,
}

/// A process-local, read-only view of shared GPU memory. CUDA access rights apply
/// to this mapping only. A trusted peer holding the FD can create other mappings.
/// Drop releases the mapping without waiting for GPU reads.
pub struct GpuBuffer {
    stream: Arc<CudaStream>,
    handle: sys::CUmemGenericAllocationHandle,
    address: sys::CUdeviceptr,
    size: usize,
    mapped_size: usize,
    state: State,
}

impl GpuBuffer {
    /// Consume a trusted peer's descriptor and map `mapped_size` bytes read-only
    /// on `stream`'s device. Only the first `size` bytes are payload.
    /// The stream must be outside graph capture and independent of the calling thread.
    pub(super) fn import(
        stream: Arc<CudaStream>,
        fd: OwnedFd,
        size: usize,
        mapped_size: usize,
    ) -> Result<Self> {
        ensure!((1..=mapped_size).contains(&size), "invalid GPU buffer size");
        // CU_STREAM_PER_THREAD identifies a different queue on another thread.
        ensure!(
            stream.cu_stream() as usize != 2,
            "per-thread CUDA stream unsupported"
        );
        stream.context().bind_to_thread()?;
        check_capture(&stream)?;

        let mut handle = 0;
        unsafe {
            sys::cuMemImportFromShareableHandle(
                &mut handle,
                fd.as_raw_fd() as usize as *mut c_void,
                sys::CUmemAllocationHandleType::CU_MEM_HANDLE_TYPE_POSIX_FILE_DESCRIPTOR,
            )
            .result()
        }
        .wrap_err("import GPU allocation")?;
        let mut buffer = Self {
            stream,
            handle,
            address: 0,
            size,
            mapped_size,
            state: State::Handle,
        };
        validate_mapping(handle, mapped_size)?;
        unsafe { sys::cuMemAddressReserve(&mut buffer.address, mapped_size, 0, 0, 0).result() }
            .wrap_err("reserve GPU virtual address")?;
        buffer.state = State::Reserved;
        unsafe { sys::cuMemMap(buffer.address, mapped_size, 0, handle, 0).result() }
            .wrap_err("map shared GPU allocation")?;
        buffer.state = State::Mapped;

        let access = sys::CUmemAccessDesc {
            location: sys::CUmemLocation {
                type_: sys::CUmemLocationType::CU_MEM_LOCATION_TYPE_DEVICE,
                id: buffer.stream.context().ordinal() as i32,
            },
            flags: sys::CUmemAccess_flags::CU_MEM_ACCESS_FLAGS_PROT_READ,
        };
        unsafe { sys::cuMemSetAccess(buffer.address, mapped_size, &access, 1).result() }
            .wrap_err("set read-only GPU allocation access")?;
        Ok(buffer)
    }

    /// Bind the buffer's CUDA context and return its read-only device address.
    /// `stream` must match the import stream and context.
    ///
    /// # Safety
    /// Read only the first [`Self::size`] bytes, exclusively on `stream` with
    /// its context current. Ensure all GPU reads complete before dropping the
    /// buffer. Exclude graph capture during submission. Never capture the pointer
    /// in a graph, change mapping permissions, or free the mapping.
    pub unsafe fn device_ptr(&self, stream: &CudaStream) -> Result<sys::CUdeviceptr> {
        ensure!(self.stream.as_ref() == stream, "wrong GPU buffer stream");
        stream.context().bind_to_thread()?;
        check_capture(stream)?;
        Ok(self.address)
    }

    /// Synchronously copy the payload into a slice of exactly [`Self::size`] bytes.
    /// CUDA may reject the copy if it conflicts with graph capture.
    pub fn copy_to_host(&self, dst: &mut [u8]) -> Result<()> {
        ensure!(dst.len() == self.size, "GPU buffer copy size mismatch");
        self.stream.context().bind_to_thread()?;
        // SAFETY: Both ranges live through the synchronous copy. cuMemcpyDtoH_v2
        // uses the non-capturable legacy stream, so no graph can retain either pointer.
        unsafe { memcpy_dtoh_sync(dst, self.address) }.wrap_err("copy GPU buffer to host")
    }

    /// The logical payload length in bytes, excluding allocation padding.
    pub fn size(&self) -> usize {
        self.size
    }

    fn release(&mut self) -> Result<()> {
        self.stream.context().bind_to_thread()?;
        if self.state == State::Mapped {
            unsafe { sys::cuMemUnmap(self.address, self.mapped_size).result() }
                .wrap_err("unmap GPU allocation")?;
        }
        if self.state != State::Handle {
            unsafe { sys::cuMemAddressFree(self.address, self.mapped_size).result() }
                .wrap_err("free GPU virtual address")?;
        }
        unsafe { sys::cuMemRelease(self.handle).result() }.wrap_err("release GPU allocation")
    }
}

impl Drop for GpuBuffer {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            // Retain the context and stream along with any remaining CUDA resources.
            std::mem::forget(self.stream.clone());
            tracing::error!(?error, "leaking shared GPU resources after cleanup failure");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_aligned_mappings_beyond_128_mib() -> Result<()> {
        validate_mapped_size(4096, 4096)?;
        validate_mapped_size(128 * 1024 * 1024 + 4096, 4096)
    }

    #[test]
    fn rejects_empty_or_misaligned_mappings() {
        assert!(validate_mapped_size(0, 4096).is_err());
        assert!(validate_mapped_size(4096, 0).is_err());
        assert!(validate_mapped_size(4097, 4096).is_err());
    }
}
