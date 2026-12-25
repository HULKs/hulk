//! Camera-free, cross-process GPU transport check. Run on the Orin:
//! cargo run -p ros-z --features gpu --example gpu_pubsub
use std::time::Duration;

use color_eyre::eyre::{Result, ensure};
use cudarc::driver::{CudaContext, CudaStream, sys};
use ros_z::{
    gpu::{BufferDescriptor, BufferExporter, BufferImporter, GpuBuffer, PublisherNotFound},
    prelude::*,
};

const ENDPOINT: &str = "tcp/127.0.0.1:17447";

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
    ensure!(
        flags == sys::CUmemAccess_flags::CU_MEM_ACCESS_FLAGS_PROT_READ as u64,
        "expected read-only GPU mapping, got access flags {flags:#x}"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    color_eyre::install()?;
    let consumer = std::env::args().nth(1).as_deref() == Some("--consumer");
    let config = if consumer {
        ros_z::config::SessionConfigBuilder::new()
            .with_router_endpoint(ENDPOINT)
            .with_override("mode", "client".into(), "Connect only to the probe router")
            .build_config()
    } else {
        ros_z::config::RouterConfigBuilder::new()
            .with_listen_endpoint(ENDPOINT)
            .build_config()
    }
    .map_err(|error| color_eyre::eyre::eyre!(error))?;
    let context = ContextBuilder::default()
        .with_zenoh_config(config)
        .build()
        .await?;
    let node = context
        .create_node(if consumer {
            "gpu_probe_consumer"
        } else {
            "gpu_probe_producer"
        })
        .build()
        .await?;
    let cuda = CudaContext::new(0)?;
    let stream = cuda.new_stream()?;
    if consumer {
        let images = node
            .subscriber::<BufferDescriptor>("/gpu_probe/image")
            .build()
            .await?;
        let release = node
            .subscriber::<bool>("/gpu_probe/release")
            .build()
            .await?;
        let ack = node.publisher::<u32>("/gpu_probe/ack").build().await?;
        let descriptor = tokio::time::timeout(Duration::from_secs(20), images.recv()).await??;
        let other_stream = cuda.new_stream()?;
        let mut importer = BufferImporter::new(stream.clone());
        let first = importer
            .import(&descriptor)?
            .ok_or_else(|| color_eyre::eyre::eyre!("probe allocation expired"))?;
        let second = BufferImporter::new(other_stream.clone())
            .import(&descriptor)?
            .ok_or_else(|| color_eyre::eyre::eyre!("probe expired before second import"))?;
        let repeated = importer
            .import(&descriptor)?
            .ok_or_else(|| color_eyre::eyre::eyre!("probe expired on repeat import"))?;
        // Safety: never use the pointer if the wrong stream is accepted.
        ensure!(
            unsafe { first.device_ptr(&other_stream) }.is_err(),
            "first import accepted the second import's stream"
        );
        ack.publish(node.clock().now(), &1).await?;
        tokio::time::timeout(Duration::from_secs(20), release.recv()).await??;
        // Drop the first import before reading the second.
        for (buffer, stream) in [
            (first, &stream),
            (second, &other_stream),
            (repeated, &stream),
        ] {
            ensure!(buffer.size() == size_of::<u32>(), "unexpected payload size");
            check_read_only(&buffer, stream)?;
            let mut value = [0; size_of::<u32>()];
            buffer.copy_to_host(&mut value)?;
            ensure!(
                u32::from_ne_bytes(value) == 41,
                "imported GPU allocation has incorrect contents"
            );
        }
        ack.publish(node.clock().now(), &42).await?;
        println!(
            "PASS: wrong stream rejected; all three imports outlive the exporter independently"
        );
    } else {
        let images = node
            .publisher::<BufferDescriptor>("/gpu_probe/image")
            .build()
            .await?;
        let release = node.publisher::<bool>("/gpu_probe/release").build().await?;
        let ack = node.subscriber::<u32>("/gpu_probe/ack").build().await?;
        let mut exporter = BufferExporter::new()?;
        let mut writable = exporter.allocate(stream.clone(), size_of::<u32>())?;
        // Safety: initialize the entire payload on the allocation stream before finish.
        unsafe {
            sys::cuMemsetD32Async(writable.device_ptr(), 41, 1, stream.cu_stream()).result()?;
        }
        let (buffer, descriptor) = writable.finish()?;
        check_read_only(&buffer, &stream)?;
        // Only the exporter's retained FD keeps the allocation alive for import.
        drop(buffer);
        let mut child = tokio::process::Command::new(std::env::current_exe()?)
            .arg("--consumer")
            .kill_on_drop(true)
            .spawn()?;
        tokio::time::timeout(Duration::from_secs(20), async {
            while !images.has_subscribers() || !release.has_subscribers() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        images.publish(node.clock().now(), &descriptor).await?;
        ensure!(
            tokio::time::timeout(Duration::from_secs(20), ack.recv()).await?? == 1,
            "expected import acknowledgement"
        );
        drop(exporter);
        match BufferImporter::new(stream).import(&descriptor) {
            Err(error) if error.downcast_ref::<PublisherNotFound>().is_some() => {}
            Err(error) => return Err(error),
            Ok(_) => color_eyre::eyre::bail!("expected PublisherNotFound after exporter shutdown"),
        }
        release.publish(node.clock().now(), &true).await?;
        ensure!(
            tokio::time::timeout(Duration::from_secs(20), ack.recv()).await?? == 42,
            "expected content acknowledgement"
        );
        ensure!(
            tokio::time::timeout(Duration::from_secs(20), child.wait())
                .await??
                .success(),
            "consumer failed"
        );
        println!("PASS: ROS-Z cross-process GPU pub/sub; no pixel serialization");
    }
    Ok(())
}
