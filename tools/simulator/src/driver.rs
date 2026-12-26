//! A shared handle and a physics-thread control cycle for each player.
use crate::{
    robot_io::Observation,
    robotics::{HulkCycle, HulkDriver},
    simulated_sdk::Control,
};
use color_eyre::Result;
use ros_z::time::Time;
use std::sync::{Arc, atomic::AtomicBool};
use tokio::sync::watch;

use crate::observations::CameraScene;

// Keep each native player's network lease alive for the lifetime of the handle.
#[derive(Clone)]
pub(crate) enum Driver {
    Hulk {
        driver: Arc<HulkDriver>,
        _network: Arc<crate::network::Connection>,
    },
}

impl Driver {
    pub fn bind(&self) -> RobotCycle {
        match self {
            Self::Hulk { driver, .. } => RobotCycle::Hulk(Box::new(HulkCycle::new(driver.clone()))),
        }
    }

    pub fn poll(&self) -> Option<String> {
        self.hulk().and_then(HulkDriver::poll)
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
        }
    }

    pub fn penalized(&self) -> bool {
        match self {
            Self::Hulk { driver, .. } => driver.penalized(),
        }
    }

    pub fn received_second_half_initial(&self) -> bool {
        match self {
            Self::Hulk { driver, .. } => driver.received_second_half_initial(),
        }
    }

    pub fn whistle(&self) {
        match self {
            Self::Hulk { driver, .. } => driver.whistle(),
        }
    }

    pub fn led_color(&self) -> Option<booster::LedColor> {
        match self {
            Self::Hulk { driver, .. } => driver.led_color(),
        }
    }

    pub fn hulk(&self) -> Option<&HulkDriver> {
        match self {
            Self::Hulk { driver, .. } => Some(driver),
        }
    }
}

/// Bound once and kept through scene rebuilds. Only capture workers borrow it in parallel.
pub(crate) enum RobotCycle {
    Hulk(Box<HulkCycle>),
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
        }
    }

    pub fn finish_step(&mut self, stopped: &AtomicBool) -> Result<watch::Ref<'_, Control>, String> {
        match self {
            Self::Hulk(c) => c.finish_step(stopped),
        }
    }

    pub fn reset(&mut self, away: bool) -> Result<(), String> {
        match self {
            Self::Hulk(c) => c.reset(away),
        }
    }

    pub fn starting(&self) -> bool {
        matches!(self, Self::Hulk(c) if c.starting())
    }

    pub fn finish_publication(&mut self) -> Result<(), String> {
        match self {
            Self::Hulk(c) => c.finish_publication(),
        }
    }

    pub fn publish_frame(&mut self) {
        match self {
            Self::Hulk(c) => c.publish_frame(),
        }
    }

    pub fn camera_due(&self, frame_due: bool, _running: bool) -> bool {
        match self {
            Self::Hulk(_) => frame_due,
        }
    }

    pub fn capture(&mut self, scene: CameraScene<'_>, time: Time, sequence: u64, epoch: u64) {
        match self {
            Self::Hulk(c) => c.capture(scene, time, sequence, epoch),
        }
    }
}

impl crate::buttons::ButtonInput for Driver {
    fn button_event(&self, button: i32, event: booster::ButtonEventType) -> Result<()> {
        match self {
            Self::Hulk { driver, .. } => driver.button_event(button, event),
        }
    }
}
