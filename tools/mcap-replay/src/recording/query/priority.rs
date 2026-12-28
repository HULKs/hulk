use super::*;
use ros_z::{Message, message::WireEncoder};
use ros_z_debug::query::TimeProjection;

async fn indexed(file: &tempfile::NamedTempFile) -> Result<(QueryRecording, IndexKey, Arc<Index>)> {
    let (cache, _cleanup) = IndexCache::new(1024)?;
    let recording = QueryRecording::new(
        Recording::open(file.path(), "/replay")?,
        "fixture".into(),
        CancellationToken::new(),
        Arc::new(cache),
    )?;
    let key = (
        recording.channel("/replay/images")?,
        TimeProjection::SourceTime,
    );
    let index = recording.cache.index(
        &recording.owner,
        &recording.recording,
        &recording.cancel,
        1,
        &key,
        recording.acquire_build().await,
    )?;
    Ok((recording, key, index))
}

#[tokio::test]
async fn payload_budget_follows_selection_order_across_chunks() -> Result<()> {
    let file = tests::fixture_records(true, true, &[(0, 1, 1, 1), (0, 2, 2, 2)]);
    let (mut recording, key, index) = indexed(&file).await?;
    assert!(index.entries[0].chunk_id < index.entries[1].chunk_id);
    let budget = <Time as Message>::Codec::serialize(&Time::zero())?.len() + 1;
    let records = recording.load_records(&[Some(key)], &[Some(index)], &[(0, 1), (0, 0)], budget);
    assert_eq!(records[0].as_ref().unwrap().time, Time::from_nanos(2));
    assert!(records[1].as_ref().unwrap_err().contains("payload exceeds"));
    Ok(())
}

#[tokio::test]
async fn alternating_source_times_bound_oversized_chunk_decodes() -> Result<()> {
    let template = tests::fixture_records(true, true, &[(0, 1, 1, 1)]);
    let summary = mcap::Summary::read(&std::fs::read(template.path())?)?.unwrap();
    let channel = summary.channels.values().next().unwrap();
    let file = tempfile::NamedTempFile::new()?;
    let mut writer = mcap::WriteOptions::new()
        .chunk_size(None)
        .create(file.reopen()?)?;
    let padding = vec![0; 33 * 1024 * 1024];
    for parity in 0..2 {
        for time in (1 + parity..=8).step_by(2).chain([100]) {
            writer.write(&mcap::Message {
                channel: channel.clone(),
                sequence: time as u32,
                log_time: time,
                publish_time: time,
                data: std::borrow::Cow::Borrowed(if time == 100 { &padding } else { &[1] }),
            })?;
        }
        writer.flush()?;
    }
    writer.finish()?;
    let (mut recording, key, index) = indexed(&file).await?;
    assert!(
        index.entries[..8]
            .windows(2)
            .all(|pair| pair[0].chunk_id != pair[1].chunk_id)
    );
    let locations: Vec<_> = (0..8).map(|slot| (0, slot)).collect();
    let records = recording.load_records(&[Some(key)], &[Some(index)], &locations, 5);
    for (slot, record) in records.iter().enumerate() {
        assert_eq!(record.is_ok(), slot < 5);
    }
    assert!((2..=4).contains(&recording.recording.decoded_chunks));
    Ok(())
}
