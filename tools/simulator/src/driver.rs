//! A shared handle and a physics-thread control cycle for each player.
use crate::{
    robot_io::Observation,
    robotics::{HulkCycle, HulkDriver},
    simulated_sdk::Control,
};
use color_eyre::Result;
use ros_z::time::Time;
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use tokio::sync::watch;

#[cfg(all(unix, feature = "external"))]
pub(crate) use crate::external::StepBatch;
use crate::observations::CameraScene;
#[cfg(all(unix, feature = "external"))]
use crate::observations::WorldSnapshot;

// Keep each native player's network lease alive for the lifetime of the handle.
#[derive(Clone)]
pub(crate) enum Driver {
    Hulk {
        driver: Arc<HulkDriver>,
        _network: Arc<crate::network::Connection>,
    },
    #[cfg(all(unix, feature = "external"))]
    External(Arc<crate::external::ExternalDriver>),
}

impl Driver {
    pub fn bind(&self) -> RobotCycle {
        match self {
            Self::Hulk { driver, .. } => RobotCycle::Hulk(Box::new(HulkCycle::new(driver.clone()))),
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => RobotCycle::External(driver.clone().bind()),
        }
    }

    pub fn poll(&self) -> Option<String> {
        self.hulk().and_then(HulkDriver::poll)
    }

    pub fn reply_timeout(&self) -> Duration {
        match self {
            Self::Hulk { .. } => Duration::ZERO,
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => driver.reply_timeout,
        }
    }

    pub fn synchronize_time(&self, time: Time) -> Result<()> {
        if let Some(io) = self.hulk() {
            io.synchronize_time(time)?;
        }
        Ok(())
    }

    pub fn away(&self) -> bool {
        match self {
            Self::Hulk { driver, .. } => driver.away(),
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => driver.away(),
        }
    }

    pub fn penalized(&self) -> bool {
        match self {
            Self::Hulk { driver, .. } => driver.penalized(),
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => driver.penalized(),
        }
    }

    pub fn received_second_half_initial(&self) -> bool {
        match self {
            Self::Hulk { driver, .. } => driver.received_second_half_initial(),
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => driver.received_second_half_initial(),
        }
    }

    pub fn whistle(&self) {
        match self {
            Self::Hulk { driver, .. } => driver.whistle(),
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => driver.whistle(),
        }
    }

    pub fn led_color(&self) -> Option<booster::LedColor> {
        match self {
            Self::Hulk { driver, .. } => driver.led_color(),
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => driver.led_color(),
        }
    }

    pub fn hulk(&self) -> Option<&HulkDriver> {
        match self {
            Self::Hulk { driver, .. } => Some(driver),
            #[cfg(all(unix, feature = "external"))]
            Self::External(_) => None,
        }
    }
}

/// Bound once and kept through scene rebuilds. Only capture workers borrow it in parallel.
pub(crate) enum RobotCycle {
    Hulk(Box<HulkCycle>),
    #[cfg(all(unix, feature = "external"))]
    External(Box<crate::external::ExternalCycle>),
}

impl RobotCycle {
    pub fn begin_step(
        &mut self,
        observation: Observation,
        time: Time,
        advancing: bool,
    ) -> Result<(), String> {
        match self {
            Self::Hulk(c) => c.begin_step(observation, time, advancing),
            #[cfg(all(unix, feature = "external"))]
            Self::External(c) => c.begin_step(observation, time, advancing),
        }
    }

    pub fn finish_step(&mut self, stopped: &AtomicBool) -> Result<watch::Ref<'_, Control>, String> {
        match self {
            Self::Hulk(c) => c.finish_step(stopped),
            #[cfg(all(unix, feature = "external"))]
            Self::External(c) => c.finish_step(stopped),
        }
    }

    pub fn reset(&mut self, away: bool) -> Result<(), String> {
        match self {
            Self::Hulk(c) => c.reset(away),
            #[cfg(all(unix, feature = "external"))]
            Self::External(c) => c.reset(away),
        }
    }

    pub fn starting(&self) -> bool {
        matches!(self, Self::Hulk(c) if c.starting())
    }

    pub fn finish_publication(&mut self) -> Result<(), String> {
        match self {
            Self::Hulk(c) => c.finish_publication(),
            #[cfg(all(unix, feature = "external"))]
            Self::External(_) => Ok(()),
        }
    }

    pub fn publish_frame(&mut self) {
        match self {
            Self::Hulk(c) => c.publish_frame(),
            #[cfg(all(unix, feature = "external"))]
            Self::External(_) => (),
        }
    }

    #[cfg(all(unix, feature = "external"))]
    pub fn world_due(&self) -> bool {
        matches!(self, Self::External(c) if c.world_due())
    }

    #[cfg(all(unix, feature = "external"))]
    pub fn set_world(&mut self, world: &Arc<WorldSnapshot>) {
        if let Self::External(c) = self
            && c.world_due()
        {
            c.set_world(world.clone());
        }
    }

    pub fn camera_due(&self, frame_due: bool, _running: bool) -> bool {
        match self {
            Self::Hulk(_) => frame_due,
            #[cfg(all(unix, feature = "external"))]
            Self::External(c) => _running && c.camera_due(),
        }
    }

    pub fn capture(&mut self, scene: CameraScene<'_>, time: Time, sequence: u64, epoch: u64) {
        match self {
            Self::Hulk(c) => c.capture(scene, time, sequence, epoch),
            #[cfg(all(unix, feature = "external"))]
            Self::External(c) => c.capture_camera(scene),
        }
    }
}

#[cfg(all(unix, feature = "external"))]
impl StepBatch {
    /// Drain all outstanding exchanges in roster order outside the world lock.
    pub fn finish<'a>(
        &mut self,
        cycles: impl Iterator<Item = &'a mut RobotCycle>,
        cancelled: &tokio_util::sync::CancellationToken,
    ) -> Result<(), String> {
        let external = cycles.filter_map(|cycle| match cycle {
            RobotCycle::External(c) => Some(c.as_mut()),
            RobotCycle::Hulk(_) => None,
        });
        self.finish_external(external, cancelled)
    }
}

impl crate::buttons::ButtonInput for Driver {
    fn button_event(&self, button: i32, event: booster::ButtonEventType) -> Result<()> {
        match self {
            Self::Hulk { driver, .. } => driver.button_event(button, event),
            #[cfg(all(unix, feature = "external"))]
            Self::External(driver) => driver.button_event(button, event),
        }
    }
}
