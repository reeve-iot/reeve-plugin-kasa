use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use kasa_core::crypto::xor;
use kasa_core::discovery::{LEGACY_DISCOVERY_PORT, TDP_DISCOVERY_PORT, generate_tdp_discovery_query};
use kasa_core::transport::{klap, legacy};
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout_at};

use crate::addresses::{Neighbourhood, may_be_a_device};
use crate::config::Config;
use crate::reading::bounded;
use crate::trouble::Trouble;

const MOST_ANSWERS: usize = 512;
const MOST_BROADCASTS: usize = 16;
const LONGEST_ANSWER: usize = 4096;
const HEADER: usize = 16;
const QUESTIONS: u32 = 3;
const OLD_QUESTION: &str = r#"{"system":{"get_sysinfo":{}}}"#;

#[cfg(not(test))]
const LISTENING: Duration = Duration::from_secs(6);
#[cfg(test)]
const LISTENING: Duration = Duration::from_millis(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speech {
    Old,
    KlapOld,
    KlapNew,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub address: SocketAddrV4,
    pub speech: Speech,
    pub has_answered: bool,
    pub trouble: Option<Trouble>,
}

#[derive(Debug, Default)]
pub struct Search {
    pub found: Vec<Found>,
    pub troubles: Vec<String>,
}

pub async fn search(config: &Config) -> Search {
    let mut search = Search::default();
    let neighbourhood = Arc::new(Neighbourhood::of_this_machine());
    let mut listed = Vec::new();
    for name in &config.addresses {
        match resolve(name).await {
            Some(ip) if may_be_a_device(ip) && !neighbourhood.names_a_whole_network(ip) => listed.push(ip),
            Some(_) => search.troubles.push(format!("{name}: this is an address that no device can have.")),
            None => search.troubles.push(format!("{name}: the name cannot be resolved.")),
        }
    }
    let new_question = match tokio::task::spawn_blocking(new_question).await {
        Ok(Ok(question)) => question,
        _ => {
            search.troubles.push("The search failed: its question cannot be made.".to_owned());
            return search;
        }
    };
    let mut asked = JoinSet::new();
    for ip in &listed {
        asked.spawn(ask(*ip, None, new_question));
    }
    if config.searches {
        for broadcast in broadcasts(&neighbourhood) {
            asked.spawn(ask(broadcast, Some(neighbourhood.clone()), new_question));
        }
    }
    let mut answers: BTreeMap<Ipv4Addr, Vec<Found>> = BTreeMap::new();
    let mut is_cut_off = false;
    while let Some(outcome) = asked.join_next().await {
        match outcome {
            Ok(Ok((found, was_cut_off))) => {
                is_cut_off |= was_cut_off;
                for answer in found {
                    answers.entry(*answer.address.ip()).or_default().push(answer);
                }
            }
            Ok(Err(reason)) => search.troubles.push(format!("The search failed: {reason}.")),
            Err(_) => {}
        }
    }
    if is_cut_off {
        search.troubles.push(format!("The search was cut off after {MOST_ANSWERS} answers; look for what sends them."));
    }
    let is_foreign = |found: &Found| matches!(found.trouble, Some(Trouble::OtherPlugin | Trouble::Unsupported(_)));
    let chosen = answers.into_values().filter_map(|answers| choose(answers, config.account.is_some()));
    search.found = chosen.filter(|found| !is_foreign(found) || listed.contains(found.address.ip())).collect();
    for ip in listed {
        if !search.found.iter().any(|found| *found.address.ip() == ip) {
            search.found.push(Found {
                address: SocketAddrV4::new(ip, 0),
                speech: Speech::Unknown,
                has_answered: false,
                trouble: None,
            });
        }
    }
    search
}

fn choose(answers: Vec<Found>, has_account: bool) -> Option<Found> {
    let rank = |found: &Found| match (&found.trouble, found.speech) {
        (Some(Trouble::OtherPlugin | Trouble::Unsupported(_)), _) => 3,
        (None, Speech::Old) if has_account => 2,
        (None, Speech::Old) => 0,
        (None, _) => 1,
        (Some(_), _) => 4,
    };
    let mut best = answers.into_iter().min_by_key(rank)?;
    if best.trouble.is_none() && best.speech != Speech::Old && !has_account {
        best.trouble = Some(Trouble::NoAccount);
    }
    Some(best)
}

fn new_question() -> io::Result<&'static [u8]> {
    static QUESTION: OnceLock<Vec<u8>> = OnceLock::new();
    if let Some(question) = QUESTION.get() {
        return Ok(question);
    }
    let (question, _) = generate_tdp_discovery_query()?;
    Ok(QUESTION.get_or_init(|| question))
}

async fn ask(
    target: Ipv4Addr,
    neighbourhood: Option<Arc<Neighbourhood>>,
    new_question: &[u8],
) -> Result<(Vec<Found>, bool), String> {
    let failed = |_| format!("{target} cannot be asked");
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.map_err(failed)?;
    socket.set_broadcast(true).map_err(failed)?;
    let old_question = xor::encrypt_udp(OLD_QUESTION);
    let mut found = Vec::new();
    let mut count = 0;
    let mut buffer = [0; LONGEST_ANSWER];
    for _ in 0..QUESTIONS {
        let next = Instant::now() + LISTENING / QUESTIONS;
        let old = socket.send_to(&old_question, (target, LEGACY_DISCOVERY_PORT)).await;
        let new = socket.send_to(new_question, (target, TDP_DISCOVERY_PORT)).await;
        old.or(new).map_err(failed)?;
        while let Ok(answer) = timeout_at(next, socket.recv_from(&mut buffer)).await {
            let Ok((size, SocketAddr::V4(from))) = answer else { continue };
            count += 1;
            if count > MOST_ANSWERS {
                return Ok((found, true));
            }
            let is_asked = neighbourhood.as_ref().map_or(*from.ip() == target, |own| own.holds(*from.ip()));
            if !is_asked || !may_be_a_device(*from.ip()) {
                continue;
            }
            let answer = read(*from.ip(), from.port(), &buffer[..size]);
            if let Some(answer) = answer.filter(|answer| !found.contains(answer)) {
                found.push(answer);
            }
        }
    }
    Ok((found, false))
}

fn read(ip: Ipv4Addr, port: u16, answer: &[u8]) -> Option<Found> {
    match port {
        LEGACY_DISCOVERY_PORT => read_old(ip, &serde_json::from_str(&xor::decrypt(answer)).ok()?),
        TDP_DISCOVERY_PORT => read_new(ip, &serde_json::from_slice(answer.get(HEADER..)?).ok()?),
        _ => None,
    }
}

fn read_old(ip: Ipv4Addr, answer: &Value) -> Option<Found> {
    let info = &answer["system"]["get_sysinfo"];
    let family = info["type"].as_str().or(info["mic_type"].as_str())?;
    let trouble = (!is_served(family)).then(|| not_served(info["model"].as_str()));
    let address = SocketAddrV4::new(ip, legacy::DEFAULT_PORT);
    Some(Found { address, speech: Speech::Old, has_answered: true, trouble })
}

fn read_new(ip: Ipv4Addr, answer: &Value) -> Option<Found> {
    let result = &answer["result"];
    let family = result["device_type"].as_str()?;
    let scheme = &result["mgt_encrypt_schm"];
    let trouble = if family.starts_with("SMART.TAPO") {
        Some(Trouble::OtherPlugin)
    } else if !is_served(family) {
        Some(not_served(result["device_model"].as_str()))
    } else if result["factory_default"] == true {
        Some(Trouble::Unsupported("it is not set up; set it up in the Kasa or Tapo app".to_owned()))
    } else if scheme["encrypt_type"] != "KLAP" || scheme["is_support_https"] == true {
        Some(Trouble::OtherLogin)
    } else {
        None
    };
    let port = scheme["http_port"].as_u64().and_then(|port| u16::try_from(port).ok()).filter(|port| *port != 0);
    let speech = if family.starts_with("IOT.") { Speech::KlapOld } else { Speech::KlapNew };
    let address = SocketAddrV4::new(ip, port.unwrap_or(klap::DEFAULT_PORT));
    Some(Found { address, speech, has_answered: true, trouble })
}

fn not_served(model: Option<&str>) -> Trouble {
    let model = bounded(model.unwrap_or("device of another kind"));
    Trouble::Unsupported(format!(
        "it is a {model}, which is not a plug, strip, switch, dimmer, light or hub that this plugin serves"
    ))
}

pub fn is_served(family: &str) -> bool {
    ["IOT.SMARTPLUGSWITCH", "IOT.SMARTBULB", "SMART.KASAPLUG", "SMART.KASASWITCH", "SMART.KASABULB", "SMART.KASAHUB"]
        .contains(&family)
}

async fn resolve(name: &str) -> Option<Ipv4Addr> {
    if let Ok(ip) = name.parse() {
        return Some(ip);
    }
    let addresses = tokio::net::lookup_host((name, klap::DEFAULT_PORT)).await.ok()?;
    addresses
        .filter_map(|address| match address.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .next()
}

fn broadcasts(neighbourhood: &Neighbourhood) -> Vec<Ipv4Addr> {
    let mut broadcasts = vec![Ipv4Addr::BROADCAST];
    broadcasts.extend(neighbourhood.broadcasts());
    broadcasts.sort_unstable();
    broadcasts.dedup();
    broadcasts.reverse();
    broadcasts.truncate(MOST_BROADCASTS);
    broadcasts
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 30);

    fn announced(family: &str, scheme: Value) -> Option<Found> {
        read_new(IP, &json!({"result": {"device_type": family, "mgt_encrypt_schm": scheme}}))
    }

    fn old() -> Found {
        read_old(IP, &json!({"system": {"get_sysinfo": {"mic_type": "IOT.SMARTBULB"}}})).unwrap()
    }

    #[test]
    fn a_device_with_both_protocols_is_signed_in_to_when_there_is_an_account() {
        let klap = announced("IOT.SMARTPLUGSWITCH", json!({"encrypt_type": "KLAP", "http_port": 8080})).unwrap();
        assert_eq!((klap.speech, klap.address.port()), (Speech::KlapOld, 8080));

        assert_eq!(choose(vec![old(), klap.clone()], true).unwrap().speech, Speech::KlapOld);
        assert_eq!(choose(vec![klap.clone(), old()], false).unwrap().speech, Speech::Old);
        assert_eq!(choose(vec![klap], false).unwrap().trouble, Some(Trouble::NoAccount));
    }

    #[test]
    fn every_login_but_klap_is_named_and_the_old_protocol_goes_before_it() {
        for scheme in [
            json!({"encrypt_type": "TPAP", "http_port": 80}),
            json!({"encrypt_type": "AES", "http_port": 80}),
            json!({"encrypt_type": "KLAP", "http_port": 443, "is_support_https": true}),
            json!({}),
        ] {
            let found = announced("SMART.KASAPLUG", scheme).unwrap();
            assert_eq!(found.trouble, Some(Trouble::OtherLogin));
            assert_eq!(choose(vec![found, old()], true), Some(old()));
        }
    }

    #[test]
    fn devices_of_other_kinds_are_named() {
        let klap = || json!({"encrypt_type": "KLAP", "http_port": 80});
        assert_eq!(announced("SMART.TAPOPLUG", klap()).unwrap().trouble, Some(Trouble::OtherPlugin));
        assert!(matches!(announced("SMART.IPCAMERA", klap()).unwrap().trouble, Some(Trouble::Unsupported(_))));
        let camera = read_old(IP, &json!({"system": {"get_sysinfo": {"type": "IOT.IPCAMERA"}}}));
        assert!(matches!(camera.unwrap().trouble, Some(Trouble::Unsupported(_))));
        assert_eq!(read(IP, 9999, b"junk"), None);
        assert_eq!(read(IP, 20002, b"short"), None);
    }
}
