mod addresses;
mod commands;
mod config;
mod devices;
mod gate;
mod holds;
mod memory;
mod network;
mod reading;
mod reporter;
mod search;
mod session;
mod store;
#[cfg(test)]
mod tests;
mod trouble;
mod worker;

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reeve_plugin::records::{
    ConnectionCommandRequest, ConnectionResourceRequest, HealthReport, InputCommandRequest, PluginHealthStatus,
};
use reeve_plugin::{CallHost, Host, Plugin, PluginType, Result, plugin};

use config::Config;
use network::Network;
use reporter::Reporter;

const CONNECTIONS: &str = "devices";

#[cfg(not(test))]
const TURN_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(test)]
const TURN_INTERVAL: Duration = Duration::from_millis(50);

struct Kasa {
    host: Host,
    config: Result<Config, String>,
    phase: Mutex<Phase>,
}

enum Phase {
    Waiting,
    Connected(Arc<Network>),
    Stopped,
}

fn main() -> ExitCode {
    kasa().run()
}

fn kasa() -> PluginType<Kasa> {
    plugin::<Kasa>("kasa")
        .health_get(|kasa, _| Ok(kasa.health()))
        .input_command(|kasa, caller, request| kasa.command(caller, request))
        .input_resync(|kasa, _| kasa.resync())
        .connection_lost(|kasa, _, _| {
            kasa.advance(Phase::Waiting);
            Ok(())
        })
}

impl Plugin for Kasa {
    type Config = BTreeMap<String, String>;

    fn create(host: Host, fields: Self::Config) -> Result<Self> {
        Ok(Kasa { host, config: Config::read(&fields), phase: Mutex::new(Phase::Waiting) })
    }

    fn start(self: &Arc<Self>) -> Result<()> {
        if let Ok(config) = &self.config {
            let (kasa, config) = (self.clone(), config.clone());
            std::thread::Builder::new().spawn(move || kasa.take_turns(&config))?;
        }
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        self.advance(Phase::Stopped);
        Ok(())
    }
}

impl Kasa {
    fn take_turns(&self, config: &Config) {
        let connections = ConnectionResourceRequest::new(CONNECTIONS);
        let mut last_failure = None;
        loop {
            let is_connected = match &*lock(&self.phase) {
                Phase::Stopped => return,
                Phase::Waiting => false,
                Phase::Connected(_) => true,
            };
            let turn = self.may_connect(&connections, is_connected).and_then(|may| match (is_connected, may) {
                (false, true) => self.connect(config).map(Some).inspect_err(|_| drop(self.host.connection_release(&connections))),
                (true, false) => Ok(Some(Phase::Waiting)),
                _ => Ok(None),
            });
            let failure = turn.as_ref().err().map(ToString::to_string);
            if let Some(reason) = failure.as_ref().filter(|_| failure != last_failure && !self.host.is_cancelled()) {
                self.host.warning(format!("The connections to the devices cannot be opened: {reason}"));
            }
            last_failure = failure;
            if let Ok(Some(phase)) = turn {
                self.advance(phase);
            }
            if self.host.wait_cancelled(TURN_INTERVAL) {
                return;
            }
        }
    }

    fn may_connect(&self, connections: &ConnectionResourceRequest, is_connected: bool) -> Result<bool> {
        Ok((!is_connected && self.host.connection_acquire(connections)?.held) || self.host.connection_is_owned(connections)?.held)
    }

    fn connect(&self, config: &Config) -> Result<Phase> {
        let reporter = Arc::new(Reporter::new(self.host.clone()));
        let network = Network::start(config.clone(), reporter, self.host.clone())?;
        Ok(Phase::Connected(Arc::new(network)))
    }

    fn advance(&self, next: Phase) {
        let left = {
            let mut phase = lock(&self.phase);
            if matches!(*phase, Phase::Stopped) { next } else { std::mem::replace(&mut *phase, next) }
        };
        if let Phase::Connected(network) = left {
            network.stop();
        }
    }

    fn command(&self, caller: &CallHost, request: InputCommandRequest) -> Result<()> {
        match self.network() {
            Some(network) => network.command(caller, &request.source_id, request.command),
            None => {
                let request = ConnectionCommandRequest::new(CONNECTIONS, request.source_id).with_command(request.command);
                self.host.connection_command(&request)
            }
        }
    }

    fn network(&self) -> Option<Arc<Network>> {
        match &*lock(&self.phase) {
            Phase::Connected(network) => Some(network.clone()),
            _ => None,
        }
    }

    fn resync(&self) -> Result<()> {
        match self.network() {
            Some(network) => {
                network.repeat_reports();
                Ok(())
            }
            None => self.host.connection_resync(&ConnectionResourceRequest::new(CONNECTIONS)),
        }
    }

    fn health(&self) -> HealthReport {
        if let Err(reason) = &self.config {
            return HealthReport::new(PluginHealthStatus::NotConfigured).with_message(reason);
        }
        match self.network() {
            Some(network) => network.health(),
            None => {
                let message = "Waiting for the connections to the devices, which only one replica of Reeve opens.";
                HealthReport::new(PluginHealthStatus::Healthy).with_message(message)
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
