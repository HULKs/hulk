//! Run with `cargo run -p localization-3d --example ordered_ekf`.

use std::{f32::consts::PI, time::Duration};

use booster::ImuState;
use color_eyre::{
    Result,
    eyre::{ensure, eyre},
};
use linear_algebra::{IntoTransform, point, vector};
use localization_3d::ekf::State;
use nalgebra::{Isometry3, Vector2};
use projection::intrinsic::Intrinsic;
use ros_z::{
    prelude::*,
    time::{Clock, Time},
};
use ros_z_streams::{CreateAnnouncingPublisher, CreateFutureMapBuilder};
use types::visual_localization::{
    FieldMarkAssociation, VisualAssociationSource, VisualLocalizationFrame,
};

fn ms(value: i64) -> Time {
    Time::from_nanos(value * 1_000_000)
}

// The robot stands still, one metre above the field. The camera points down.
fn image() -> VisualLocalizationFrame {
    let associations = [(-0.5, -0.4), (0.5, -0.4), (0.5, 0.4), (-0.5, 0.4)]
        .into_iter()
        .map(|(x, y)| FieldMarkAssociation {
            field_point: point![x, y, 0.0],
            detection: point![320.0 + 400.0 * x, 240.0 - 400.0 * y],
        })
        .collect();
    VisualLocalizationFrame {
        epoch: 0,
        generation: 0,
        source: VisualAssociationSource::Tracking,
        robot_to_camera: Isometry3::rotation(nalgebra::Vector3::x() * PI).framed_transform(),
        camera_intrinsic: Intrinsic::new(Vector2::repeat(400.0), point![320.0, 240.0]),
        associations,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(10), demonstrate()).await?
}

async fn demonstrate() -> Result<()> {
    let clock = Clock::logical(ms(0));
    let context = ContextBuilder::isolated_for_test()
        .with_clock(clock.clone())
        .build()
        .await?;
    let node = context.create_node("ordered_ekf").build().await?;
    let inertial = node.announcing_publisher::<ImuState>("imu").await?;
    let visual = node
        .announcing_publisher::<VisualLocalizationFrame>("image_features")
        .await?;
    let lag = Duration::from_millis(2);
    let mut inputs = node
        .create_future_map_builder()
        .create_future_subscriber::<ImuState>("imu", lag)
        .await?
        .create_future_subscriber::<VisualLocalizationFrame>("image_features", lag)
        .await?
        .build();

    let rest = ImuState {
        linear_acceleration: vector![0.0, 0.0, 9.81],
        ..Default::default()
    };
    inertial.announce(ms(0)).await?.publish(&rest).await?;
    clock.set_time(ms(10))?;
    let mut held = loop {
        if let Some((Some(sample), _)) = inputs.recv().await?.persistent.remove(&ms(0)) {
            break sample;
        }
    };
    let exposure = visual.announce(ms(10)).await?;
    // The simulated clock can outrun the receiver. Send an empty frame on the same channel so we
    // know the earlier exposure is queued before we advance time.
    let mut empty = image();
    empty.associations.clear();
    visual.announce(ms(9)).await?.publish(&empty).await?;
    loop {
        if inputs.recv().await?.temporary.contains_key(&ms(9)) {
            break;
        }
    }
    clock.set_time(ms(20))?;
    inertial.announce(ms(20)).await?.publish(&rest).await?;
    loop {
        let item = inputs.recv().await?;
        ensure!(
            item.persistent.keys().all(|&time| time == ms(9)),
            "committed past the pending exposure"
        );
        if item.temporary.contains_key(&ms(20)) {
            break;
        }
    }
    clock.set_time(ms(35))?;
    inertial.announce(ms(35)).await?.publish(&rest).await?;
    loop {
        let item = inputs.recv().await?;
        ensure!(
            item.persistent.is_empty(),
            "committed past the pending exposure"
        );
        if item.temporary.contains_key(&ms(35)) {
            break;
        }
    }
    exposure.publish(&image()).await?;
    clock.set_time(ms(38))?;

    let parameters = json5::from_str(include_str!(
        "../../../../../etc/parameters/base/localization3d.json5"
    ))?;
    let local = Isometry3::translation(0.0, 0.0, 1.0).framed_transform();
    let initial = State::new(ms(0), local, &parameters);
    // Initialize the alignment with a different exposure from the one used for tracking.
    let mut startup = image();
    startup.source = VisualAssociationSource::Global;
    for mark in &mut startup.associations {
        mark.detection.inner.x -= 8.0;
    }
    let mut filter = initial
        .with_alignment(
            Isometry3::translation(0.02, 0.0, 1.0).framed_transform(),
            &startup,
            &parameters.visual,
        )
        .ok_or_else(|| eyre!("invalid initial alignment"))?;
    let mut time = ms(0);
    let mut applied = Vec::new();
    let mut accepted = 0;
    while time < ms(35) {
        for (next, (imu, frame)) in inputs.recv().await?.persistent {
            ensure!(next > time, "late input after commit");
            filter.predict(next, &held, linear_algebra::Vector3::zeros())?;
            time = next;
            if let Some(sample) = imu {
                held = sample;
            }
            if let Some(frame) = frame
                && let Some(updated) = filter.corrected_by_marks(&frame, &parameters.visual)
            {
                accepted += frame.associations.len();
                filter = updated;
            }
            applied.push(time);
        }
    }
    let estimate = filter
        .field_estimate()
        .ok_or_else(|| eyre!("missing alignment"))?;
    let error = (estimate.pose.inner.translation.vector - nalgebra::Vector3::z()).norm();
    ensure!(
        applied == [ms(10), ms(20), ms(35)],
        "unexpected commit sequence: {applied:?}"
    );
    ensure!(
        accepted == 4 && error < 0.02 && estimate.covariance.cholesky().is_some(),
        "invalid posterior: {accepted} accepted marks, position error {error} m"
    );
    println!(
        "Image exposed at 10 ms, delivered at 35 ms. Committed image@10, IMU@20, IMU@35.\nPosition error: 20 mm -> {:.1} mm ({accepted} marks).",
        error * 1000.0
    );
    Ok(())
}
