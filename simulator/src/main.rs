use std::error::Error;
use std::net::Ipv4Addr;

use kasa_simulator::{Login, Model, Options, Simulator};

const USAGE: &str = "Usage: kasa-simulator <model>[:klap1|:klap-mixed|:klap|:tpap]@<address> ...
The account is kasa@example.com with the password simulator. Port 80 needs the right to bind a low port.
Models:";

fn main() -> Result<(), Box<dyn Error>> {
    let wanted: Vec<String> = std::env::args().skip(1).collect();
    let devices = wanted.iter().enumerate().map(|(index, text)| device(text, index)).collect::<Option<Vec<_>>>();
    let Some(devices) = devices.filter(|devices| !devices.is_empty()) else {
        let models: Vec<&str> = Model::ALL.iter().map(|model| model.name()).collect();
        println!("{USAGE} {}", models.join(", "));
        return Ok(());
    };
    let mut running = Vec::new();
    for options in devices {
        println!("{} at {}", options.model.name(), options.address);
        running.push(Simulator::start(options)?);
    }
    loop {
        std::thread::park();
    }
}

fn device(text: &str, index: usize) -> Option<Options> {
    let (name, address) = text.split_once('@')?;
    let (name, login) = name.split_once(':').unwrap_or((name, ""));
    let model = Model::ALL.into_iter().find(|model| model.name().eq_ignore_ascii_case(name))?;
    let address: Ipv4Addr = address.parse().ok()?;
    let login = match login {
        "" if model.is_old() => Login::None,
        "" | "klap" => Login::Klap,
        "klap1" => Login::FirstKlap,
        "klap-mixed" => Login::MixedKlap,
        "tpap" => Login::Tpap,
        _ => return None,
    };
    Some(Options {
        model,
        login,
        username: "kasa@example.com".to_owned(),
        password: "simulator".to_owned(),
        nickname: format!("Simulated {}", model.name()),
        mac: format!("5C-62-8B-00-00-{:02X}", index + 1),
        address,
        port: 80,
        answers_discovery: true,
        speaks_the_old_protocol: login == Login::None,
    })
}
