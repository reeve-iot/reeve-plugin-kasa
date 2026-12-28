#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::process::ExitCode;

use reeve_plugin::records::{HealthReport, PluginHealthStatus};
use reeve_plugin::{Host, Plugin, PluginType, Result, plugin};

struct Kasa;

fn main() -> ExitCode {
    kasa().run()
}

fn kasa() -> PluginType<Kasa> {
    plugin::<Kasa>("kasa").health_get(|kasa, _| Ok(kasa.health()))
}

impl Plugin for Kasa {
    type Config = BTreeMap<String, String>;

    fn create(_host: Host, _config: Self::Config) -> Result<Self> {
        Ok(Kasa)
    }
}

impl Kasa {
    fn health(&self) -> HealthReport {
        HealthReport::new(PluginHealthStatus::Healthy).with_message("No devices yet.")
    }
}
