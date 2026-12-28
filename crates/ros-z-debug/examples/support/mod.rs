use std::{sync::Arc, time::Duration};

use ros_z::context::ContextBuilder;
use ros_z_debug::query::{Connection, Cursor, CursorHandle, Live};

#[tokio::main(worker_threads = 2)]
pub async fn run<F>(
    observe: impl FnOnce(&Connection) -> ros_z_debug::Result<F>,
) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnMut() -> ros_z_debug::Result<bool>,
{
    let context = ContextBuilder::isolated_for_test().build().await?;
    let node = Arc::new(context.create_node("demo").build().await?);
    let ticks = node.publisher::<u64>("/robot/ticks").build().await?;
    let count = node.publisher::<u64>("/robot/count").build().await?;
    let events = node.publisher::<u64>("/robot/events").build().await?;
    let heading = node.publisher::<f64>("/robot/heading").build().await?;
    let connection = Connection {
        backend: Arc::new(Live::new(node.clone(), Default::default())),
        cursor: CursorHandle::new(Cursor::Live),
    };
    let mut read = observe(&connection)?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !read()? {
            let time = node.clock().now();
            count.publish(time, &42).await?;
            events.publish(time, &1).await?;
            heading.publish(time, &0.5).await?;
            ticks.publish(time, &7).await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    })
    .await?
}
