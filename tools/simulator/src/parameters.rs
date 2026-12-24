use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ros_z::Message)]
#[message(name = "simulator::BallParameters")]
#[serde(deny_unknown_fields)]
pub struct BallParameters {
    pub mass: f32,
    pub joint_damping: f32,
    pub joint_friction_loss: f32,
    /// MuJoCo geom friction: sliding, torsional, rolling.
    pub friction: [f32; 3],
    /// MuJoCo contact solver reference parameters.
    pub solref: [f32; 2],
    /// MuJoCo contact solver impedance parameters.
    pub solimp: [f32; 5],
}

impl BallParameters {
    fn validate(&self) -> Result<(), String> {
        if !self.mass.is_finite() || self.mass <= 0.0 {
            return Err("ball.mass must be finite and positive".to_string());
        }
        for (name, value) in [
            ("joint_damping", self.joint_damping),
            ("joint_friction_loss", self.joint_friction_loss),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("ball.{name} must be finite and non-negative"));
            }
        }
        if self
            .friction
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0)
        {
            return Err("ball.friction values must be finite and non-negative".to_string());
        }

        let [reference, damping] = self.solref;
        if !reference.is_finite()
            || !damping.is_finite()
            || !((reference > 0.0 && damping > 0.0) || (reference < 0.0 && damping <= 0.0))
        {
            return Err(
                "ball.solref must use either positive standard format or negative direct format"
                    .to_string(),
            );
        }

        let [initial, final_, width, midpoint, power] = self.solimp;
        if !self.solimp.iter().all(|value| value.is_finite())
            || !(0.0..1.0).contains(&initial)
            || !(0.0..1.0).contains(&final_)
            || width <= 0.0
            || !(0.0..=1.0).contains(&midpoint)
            || power < 1.0
        {
            return Err(
                "ball.solimp must contain valid impedance, width, midpoint, and power values"
                    .to_string(),
            );
        }

        Ok(())
    }
}
