use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::Arc,
};

use color_eyre::eyre::{Result, WrapErr, ensure, eyre};
use cudarc::driver::{
    CudaStream,
    result::{memcpy_dtoh_sync, stream},
    sys,
};

use super::MAX_BUFFER_SIZE;

fn checked_mapped_size(size: usize, granularity: usize) -> Result<usize> {
    let mapped_size = size
        .checked_next_multiple_of(granularity)
        .ok_or_else(|| eyre!("invalid GPU granularity or allocation size overflow"))?;
    ensure!(
        (1..=MAX_BUFFER_SIZE).contains(&mapped_size),
        "invalid GPU mapping size"
    );
    Ok(mapped_size)
}

#[derive(PartialEq)]
enum State {
    Handle,
    Reserved,
    Mapped,
    PendingWrites,
    ReadOnly,
}

/// A process-local, read-only view of shared GPU memory. CUDA access rights apply
/// to this mapping only. A trusted peer holding the FD can create other mappings.
pub struct GpuBuffer {
    stream: Arc<CudaStream>,
    handle: sys::CUmemGenericAllocationHandle,
    address: sys::CUdeviceptr,
    size: usize,
    mapped_size: usize,
    state: State,
}

impl GpuBuffer {
    fn layout(stream: &CudaStream, size: usize) -> Result<(sys::CUmemAllocationProp, usize)> {
        ensure!(
            (1..=MAX_BUFFER_SIZE).contains(&size),
            "invalid GPU buffer size"
        );
        // CU_STREAM_PER_THREAD would synchronize a different queue on another thread.
        ensure!(
            stream.cu_stream() as usize != 2,
            "per-thread CUDA stream unsupported"
        );
        stream.context().bind_to_thread()?;
        ensure!(
            stream.capture_status()? == sys::CUstreamCaptureStatus::CU_STREAM_CAPTURE_STATUS_NONE,
            "GPU buffers require a stream outside CUDA graph capture"
        );

        // CUDA requires reserved allocation fields to be zero.
        let mut properties: sys::CUmemAllocationProp = unsafe { std::mem::zeroed() };
        properties.type_ = sys::CUmemAllocationType::CU_MEM_ALLOCATION_TYPE_PINNED;
        properties.requestedHandleTypes =
            sys::CUmemAllocationHandleType::CU_MEM_HANDLE_TYPE_POSIX_FILE_DESCRIPTOR;
        properties.location.type_ = sys::CUmemLocationType::CU_MEM_LOCATION_TYPE_DEVICE;
        properties.location.id = stream.context().ordinal() as i32;
        let mut granularity = 0;
        unsafe {
            sys::cuMemGetAllocationGranularity(
                &mut granularity,
                &properties,
                sys::CUmemAllocationGranularity_flags::CU_MEM_ALLOC_GRANULARITY_MINIMUM,
            )
            .result()
        }
        .wrap_err("query exportable GPU allocation granularity")?;
        Ok((properties, checked_mapped_size(size, granularity)?))
    }

    pub(super) fn allocate(stream: Arc<CudaStream>, size: usize) -> Result<Self> {
        let (properties, mapped_size) = Self::layout(&stream, size)?;
        let mut handle = 0;
        unsafe { sys::cuMemCreate(&mut handle, mapped_size, &properties, 0).result() }
            .wrap_err("create exportable GPU allocation")?;
        let buffer = Self::map(stream, handle, size, mapped_size)?;
        buffer.set_access(sys::CUmemAccess_flags::CU_MEM_ACCESS_FLAGS_PROT_READWRITE)?;
        // A caller can start graph capture at any time. Keep initialization private
        // and avoid CudaContext::new_stream's possible context-wide synchronization.
        let init = stream::create(stream::StreamKind::NonBlocking)
            .wrap_err("create GPU initialization stream")?;
        // Even a failed enqueue may report an earlier error. Retain everything
        // until the private stream is known to have drained.
        let buffer = ManuallyDrop::new(buffer);
        let zero = unsafe { sys::cuMemsetD8Async(buffer.address, 0, mapped_size, init).result() };
        if let Err(error) = unsafe { stream::synchronize(init) } {
            tracing::error!(
                ?error,
                "leaking GPU initialization stream and allocation after failed synchronization"
            );
            return Err(error).wrap_err("synchronize GPU initialization stream");
        }
        let buffer = ManuallyDrop::into_inner(buffer);
        unsafe { stream::destroy(init) }.wrap_err("destroy GPU initialization stream")?;
        zero.wrap_err("zero shared GPU allocation including padding")?;
        Ok(buffer)
    }

    pub(super) fn import(
        stream: Arc<CudaStream>,
        fd: OwnedFd,
        size: usize,
        mapped_size: usize,
    ) -> Result<Self> {
        let (_, expected) = Self::layout(&stream, size)?;
        ensure!(mapped_size == expected, "incompatible GPU mapping size");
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
        let mut buffer = Self::map(stream, handle, size, mapped_size)?;
        buffer.make_read_only()?;
        Ok(buffer)
    }

    fn map(
        stream: Arc<CudaStream>,
        handle: sys::CUmemGenericAllocationHandle,
        size: usize,
        mapped_size: usize,
    ) -> Result<Self> {
        let mut buffer = Self {
            stream,
            handle,
            address: 0,
            size,
            mapped_size,
            state: State::Handle,
        };
        unsafe { sys::cuMemAddressReserve(&mut buffer.address, mapped_size, 0, 0, 0).result() }
            .wrap_err("reserve GPU virtual address")?;
        buffer.state = State::Reserved;
        unsafe { sys::cuMemMap(buffer.address, mapped_size, 0, handle, 0).result() }
            .wrap_err("map shared GPU allocation")?;
        buffer.state = State::Mapped;
        Ok(buffer)
    }

    fn set_access(&self, flags: sys::CUmemAccess_flags) -> Result<()> {
        let access = sys::CUmemAccessDesc {
            location: sys::CUmemLocation {
                type_: sys::CUmemLocationType::CU_MEM_LOCATION_TYPE_DEVICE,
                id: self.stream.context().ordinal() as i32,
            },
            flags,
        };
        unsafe { sys::cuMemSetAccess(self.address, self.mapped_size, &access, 1).result() }
            .wrap_err("set shared GPU allocation access")
    }

    fn make_read_only(&mut self) -> Result<()> {
        self.set_access(sys::CUmemAccess_flags::CU_MEM_ACCESS_FLAGS_PROT_READ)?;
        self.state = State::ReadOnly;
        Ok(())
    }

    /// # Safety
    /// Bind the allocation context and enqueue writes within `size()` on the exact
    /// allocation stream before finish or drop. Exclude concurrent graph capture
    /// through finish or drop. Never capture or reuse the pointer.
    pub(super) unsafe fn writable_ptr(&mut self) -> sys::CUdeviceptr {
        assert!(matches!(self.state, State::Mapped | State::PendingWrites));
        self.state = State::PendingWrites;
        self.address
    }

    pub(super) fn finish(&mut self) -> Result<()> {
        ensure!(
            matches!(self.state, State::Mapped | State::PendingWrites),
            "GPU buffer already read-only"
        );
        self.bind_and_finish_writes()?;
        self.make_read_only()
    }

    pub(super) fn export_fd(&self) -> Result<OwnedFd> {
        ensure!(self.state == State::ReadOnly, "unfinished GPU buffer");
        self.stream.context().bind_to_thread()?;
        let mut fd: libc::c_int = -1;
        unsafe {
            sys::cuMemExportToShareableHandle(
                (&mut fd as *mut libc::c_int).cast(),
                self.handle,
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
            return Err(std::io::Error::last_os_error())
                .wrap_err("set GPU descriptor close-on-exec");
        }
        Ok(fd)
    }

    /// Bind the buffer's CUDA context and return its read-only device address.
    ///
    /// # Safety
    /// Read only the first `size()` bytes, exclusively on the supplied stream.
    /// Keep the buffer alive until all GPU reads complete; drop does not wait for
    /// reads. Exclude concurrent graph capture during submission.
    /// Never capture the pointer in a graph, change mapping permissions, or
    /// free the mapping.
    pub unsafe fn device_ptr(&self, stream: &CudaStream) -> Result<sys::CUdeviceptr> {
        ensure!(self.state == State::ReadOnly, "unfinished GPU buffer");
        ensure!(
            std::ptr::eq(self.stream.as_ref(), stream),
            "wrong GPU buffer stream"
        );
        stream.context().bind_to_thread()?;
        Ok(self.address)
    }

    /// Synchronously copy the logical payload into a slice of exactly `size()` bytes.
    /// CUDA may reject the copy if it conflicts with graph capture.
    pub fn copy_to_host(&self, dst: &mut [u8]) -> Result<()> {
        ensure!(self.state == State::ReadOnly, "unfinished GPU buffer");
        ensure!(dst.len() == self.size, "GPU buffer copy size mismatch");
        self.stream.context().bind_to_thread()?;
        // SAFETY: Both ranges live through the synchronous copy. cuMemcpyDtoH_v2
        // uses the non-capturable legacy stream, so no graph can retain either pointer.
        unsafe { memcpy_dtoh_sync(dst, self.address) }.wrap_err("copy GPU buffer to host")
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub(super) fn mapped_size(&self) -> usize {
        self.mapped_size
    }

    fn bind_and_finish_writes(&mut self) -> Result<()> {
        if self.state == State::PendingWrites {
            // cudarc binds the retained context before synchronizing the stream.
            self.stream
                .synchronize()
                .wrap_err("synchronize GPU buffer stream")?;
            self.state = State::Mapped;
        } else {
            self.stream.context().bind_to_thread()?;
        }
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        self.bind_and_finish_writes()?;
        if matches!(self.state, State::Mapped | State::ReadOnly) {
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
    fn padding_counts_toward_mapping_limit() -> Result<()> {
        assert_eq!(checked_mapped_size(1, 4096)?, 4096);
        assert_eq!(checked_mapped_size(MAX_BUFFER_SIZE, 4096)?, MAX_BUFFER_SIZE);
        assert!(checked_mapped_size(MAX_BUFFER_SIZE, 3).is_err());
        Ok(())
    }

    #[test]
    fn rejects_empty_or_overflowing_mappings() {
        assert!(checked_mapped_size(0, 4096).is_err());
        assert!(checked_mapped_size(1, 0).is_err());
        assert!(checked_mapped_size(usize::MAX, 2).is_err());
    }
}
