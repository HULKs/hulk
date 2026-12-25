use std::sync::Arc;

use color_eyre::eyre::{Result, WrapErr, eyre};
use cudarc::driver::{CudaStream, sys};
use ros_z::gpu::{BufferExporter, ExportedGpuBuffer};

fn create(
    stream: &CudaStream,
    size: usize,
) -> Result<(sys::CUmemGenericAllocationHandle, usize, sys::CUmemLocation)> {
    stream.context().bind_to_thread()?;
    // Safety: all fields admit zero, as required for CUDA's reserved fields.
    let mut properties: sys::CUmemAllocationProp = unsafe { std::mem::zeroed() };
    properties.type_ = sys::CUmemAllocationType::CU_MEM_ALLOCATION_TYPE_PINNED;
    properties.requestedHandleTypes =
        sys::CUmemAllocationHandleType::CU_MEM_HANDLE_TYPE_POSIX_FILE_DESCRIPTOR;
    properties.location.type_ = sys::CUmemLocationType::CU_MEM_LOCATION_TYPE_DEVICE;
    properties.location.id = stream.context().ordinal() as i32;
    let mut granularity = 0;
    // Safety: query the bound device with live input and output storage.
    unsafe {
        sys::cuMemGetAllocationGranularity(
            &mut granularity,
            &properties,
            sys::CUmemAllocationGranularity_flags::CU_MEM_ALLOC_GRANULARITY_MINIMUM,
        )
        .result()?;
    }
    let mapped_size = size
        .checked_next_multiple_of(granularity)
        .ok_or_else(|| eyre!("GPU allocation size overflow"))?;
    let mut handle = 0;
    // Safety: use the queried layout and a fresh handle slot.
    unsafe { sys::cuMemCreate(&mut handle, mapped_size, &properties, 0).result()? };
    Ok((handle, mapped_size, properties.location))
}

pub(super) fn produce(
    exporter: &BufferExporter,
    stream: &Arc<CudaStream>,
    size: usize,
    value: u8,
) -> Result<ExportedGpuBuffer> {
    let (handle, mapped_size, location) = create(stream, size)?;
    let access = sys::CUmemAccessDesc {
        location,
        flags: sys::CUmemAccess_flags::CU_MEM_ACCESS_FLAGS_PROT_READWRITE,
    };
    let mut address = 0;
    // Safety: reserve the whole allocation and map it once at offset zero.
    let reserve = unsafe { sys::cuMemAddressReserve(&mut address, mapped_size, 0, 0, 0).result() };
    if let Err(error) = reserve {
        // Safety: only the newly created handle is live.
        unsafe { sys::cuMemRelease(handle).result()? };
        return Err(error.into());
    }
    let release_unmapped = || {
        // Safety: both call sites own the unmapped reservation and the live handle.
        unsafe {
            let free = sys::cuMemAddressFree(address, mapped_size).result();
            let release = sys::cuMemRelease(handle).result();
            free.and(release)
        }
    };
    // Safety: the reservation and handle have the same aligned size.
    let map = unsafe { sys::cuMemMap(address, mapped_size, 0, handle, 0).result() };
    if let Err(error) = map {
        release_unmapped()?;
        return Err(error.into());
    }

    // Safety: grant the bound device write access before filling the whole
    // live mapping, including padding, on the probe's private stream.
    let fill = unsafe {
        sys::cuMemSetAccess(address, mapped_size, &access, 1)
            .result()
            .and_then(|()| {
                sys::cuMemsetD8Async(address, value, mapped_size, stream.cu_stream()).result()
            })
    };
    // Even a failed enqueue can report an earlier error. Keep the stream,
    // context and mapping alive if we cannot establish completion.
    if let Err(error) = stream.synchronize() {
        std::mem::forget(stream.clone());
        return Err(error).wrap_err("producer sync failed; retaining GPU resources");
    }
    let result = fill.map_err(Into::into).and_then(|()| {
        // Safety: the live POSIX-exportable handle has exactly mapped_size initialized
        // bytes, all writes completed, and we only query permissions before teardown.
        unsafe {
            let exported = exporter.export(handle, size, mapped_size)?;
            super::check_access(address, stream, access.flags)?;
            Ok(exported)
        }
    });
    // Safety: all GPU work is complete and the export retains its own reference.
    unsafe { sys::cuMemUnmap(address, mapped_size).result()? };
    release_unmapped()?;
    result
}
