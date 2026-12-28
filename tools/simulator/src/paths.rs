//! Runtime inputs for a single simulator checkout.
use std::{env, path::PathBuf};

use color_eyre::{
    Result,
    eyre::{ContextCompat, ensure},
};
use repository::Repository;

#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
    pub(crate) parameter_root: PathBuf,
    pub(crate) model_directory: PathBuf,
}

impl Paths {
    pub fn discover(root: Option<PathBuf>) -> Result<Self> {
        let root = match root {
            Some(root) => root,
            None => {
                Repository::find_root(env::current_dir()?)
                    .wrap_err("No HULK checkout. Use --repository-root or set HULK_DEFAULT_ROOT.")?
                    .root
            }
        };
        let root = std::path::absolute(root)?;
        ensure!(
            root.join("hulk.toml").is_file(),
            "No hulk.toml in {}",
            root.display()
        );
        Ok(Self {
            parameter_root: root.join("etc/parameters"),
            model_directory: root.join("etc/neural_networks"),
            root,
        })
    }

    /// The field preview and the robot nodes must apply these in the same order.
    pub(crate) fn parameter_layers(&self, location: &str) -> [PathBuf; 3] {
        [
            self.parameter_root.join("base"),
            self.root.join("tools/simulator/parameters"),
            self.parameter_root.join("location").join(location),
        ]
    }

    pub(crate) fn asset(&self, name: &str) -> PathBuf {
        self.root.join("tools/simulator/assets").join(name)
    }

    pub(crate) fn robot(&self) -> PathBuf {
        self.asset("k1_robot.xml")
    }

    #[cfg(test)]
    pub(crate) fn test() -> Self {
        Self::discover(None).unwrap()
    }
}
