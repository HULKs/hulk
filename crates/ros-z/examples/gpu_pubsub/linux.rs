use std::{sync::Arc, time::Duration};

use color_eyre::eyre::{Result, WrapErr, bail, ensure, eyre};
use cudarc::driver::{CudaContext, CudaStream, sys};
use ros_z::{
    config::{RouterConfigBuilder, SessionConfigBuilder},
    gpu::{BufferDescriptor, BufferExporter, BufferImporter, GpuBuffer, PublisherNotFound},
    prelude::*,
};

const ENDPOINT: &str = "tcp/127.0.0.1:17447";
const IMAGE: &str = "/gpu_probe/image";
const ACK: &str = "/gpu_probe/ack";
const RELEASE: &str = "/gpu_probe/release";
const DISCOVERY: Duration = Duration::from_secs(10);
const FRAME_BYTES: usize = 4 * 1024 * 1024;
type Images = [BufferDescriptor; 2];

#[tokio::main]
pub async fn main() -> Result<()> {
    color_eyre::install()?;
    tokio::time::timeout(Duration::from_secs(20), run()).await?
}

async fn run() -> Result<()> {
    let is_consumer = std::env::args().nth(1).as_deref() == Some("--consumer");
    let config = if is_consumer {
        SessionConfigBuilder::new()
            .with_router_endpoint(ENDPOINT)
            .with_override("mode", "client".into(), "Connect only to the probe router")
            .build_config()
    } else {
        RouterConfigBuilder::new()
            .with_listen_endpoint(ENDPOINT)
            .build_config()
    }
    .map_err(|error| eyre!(error))?;
    let builder = ContextBuilder::default().with_zenoh_config(config);
    let context = builder.build().await?;
    let role = if is_consumer { "consumer" } else { "producer" };
    let name = format!("gpu_probe_{role}");
    let node = context.create_node(name).build().await?;
    let stream = CudaContext::new(0)?.new_stream()?;
    if is_consumer {
        consumer(&node, stream).await
    } else {
        producer(&node, stream).await
    }
}

async fn producer(node: &Node, stream: Arc<CudaStream>) -> Result<()> {
    let images = node.publisher::<Images>(IMAGE).build().await?;
    let release = node.publisher::<bool>(RELEASE).build().await?;
    let ack = node.subscriber::<bool>(ACK).build().await?;
    let exporter = BufferExporter::new(images.entity().into())?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .arg("--consumer")
        .kill_on_drop(true)
        .spawn()?;
    let ready = images.wait_for_subscribers(1, DISCOVERY).await;
    ensure!(ready, "missing image subscriber");
    let ready = release.wait_for_subscribers(1, DISCOVERY).await;
    ensure!(ready, "missing release subscriber");

    let produce = |fill: Option<u8>| -> Result<_> {
        let mut writable = exporter.allocate(stream.clone(), FRAME_BYTES)?;
        if let Some(value) = fill {
            // Safety: fill the entire allocation on its own stream before finish.
            unsafe {
                let ptr = writable.device_ptr();
                sys::cuMemsetD8Async(ptr, value, FRAME_BYTES, stream.cu_stream()).result()?;
            }
        }
        let exported = writable.finish()?;
        // Safety: query the live stream before any other CUDA call can synchronize it.
        unsafe { sys::cuStreamQuery(stream.cu_stream()).result() }
            .wrap_err("producer stream incomplete or failed after finish")?;
        check_read_only(exported.buffer(), &stream)?;
        Ok(exported)
    };
    let written = produce(Some(41))?;
    let untouched = produce(None)?;
    let descriptors = [written.descriptor(), untouched.descriptor()];
    images.publish(node.clock().now(), &descriptors).await?;
    ensure!(ack.recv().await?, "expected import acknowledgement");
    drop((written, untouched));

    let importer = BufferImporter::new(stream);
    for descriptor in &descriptors {
        let unavailable = importer.import(descriptor)?.is_none();
        ensure!(unavailable, "dropped export still available");
    }
    drop(exporter);
    match importer.import(&descriptors[1]) {
        Err(error) if error.downcast_ref::<PublisherNotFound>().is_some() => {}
        Err(error) => return Err(error),
        Ok(_) => bail!("expected PublisherNotFound after exporter shutdown"),
    }
    release.publish(node.clock().now(), &true).await?;
    let status = child.wait().await?;
    ensure!(status.success(), "consumer failed: {status}");
    println!("PASS: ROS-Z cross-process GPU pub/sub; no pixel serialization");
    Ok(())
}

async fn consumer(node: &Node, stream: Arc<CudaStream>) -> Result<()> {
    let images = node.subscriber::<Images>(IMAGE).build().await?;
    let release = node.subscriber::<bool>(RELEASE).build().await?;
    let ack = node.publisher::<bool>(ACK).build().await?;
    let ready = ack.wait_for_subscribers(1, DISCOVERY).await;
    ensure!(ready, "missing ack subscriber");

    let [written, untouched] = images.recv().await?;
    let other = BufferImporter::new(stream.context().new_stream()?);
    let importer = BufferImporter::new(stream);
    let import = |source: &BufferImporter, descriptor: &BufferDescriptor| {
        let unavailable = || eyre!("GPU allocation {} unavailable", descriptor.allocation);
        source.import(descriptor)?.ok_or_else(unavailable)
    };
    let first = import(&importer, &written)?;
    let second = import(&other, &written)?;
    let repeated = import(&importer, &written)?;
    let zeroed = import(&importer, &untouched)?;
    // Safety: never use the pointer if the wrong stream is accepted.
    let wrong_stream = unsafe { first.device_ptr(other.stream()) };
    ensure!(wrong_stream.is_err(), "accepted wrong stream");
    ack.publish(node.clock().now(), &true).await?;
    ensure!(release.recv().await?, "expected exporter shutdown");

    let mut frame = vec![0; FRAME_BYTES];
    // Drop each import before reading the next.
    for (buffer, stream, expected) in [
        (first, importer.stream(), 41),
        (second, other.stream(), 41),
        (repeated, importer.stream(), 41),
        (zeroed, importer.stream(), 0),
    ] {
        ensure!(buffer.size() == FRAME_BYTES, "unexpected payload size");
        check_read_only(&buffer, stream)?;
        frame.fill(!expected); // Expose skipped or partial copies on repeated reads.
        buffer.copy_to_host(&mut frame)?;
        let matches = frame.iter().all(|&byte| byte == expected);
        ensure!(matches, "expected every GPU frame byte to be {expected}");
    }
    println!("PASS: wrong stream rejected; all imports outlive exports and exporter");
    Ok(())
}

fn check_read_only(buffer: &GpuBuffer, stream: &CudaStream) -> Result<()> {
    let location = sys::CUmemLocation {
        type_: sys::CUmemLocationType::CU_MEM_LOCATION_TYPE_DEVICE,
        id: stream.context().ordinal() as i32,
    };
    let mut flags = 0;
    // Safety: query permissions while the mapping is live without accessing its contents.
    unsafe {
        sys::cuMemGetAccess(&mut flags, &location, buffer.device_ptr(stream)?).result()?;
    }
    let read_only = sys::CUmemAccess_flags::CU_MEM_ACCESS_FLAGS_PROT_READ as u64;
    ensure!(
        flags == read_only,
        "expected read-only mapping, got flags {flags:#x}"
    );
    Ok(())
}
