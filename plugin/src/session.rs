use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::SocketAddrV4;
use std::time::Duration;

use kasa_core::transport::{KlapTransport, LegacyTransport, Transport, legacy};
use kasa_core::{Credentials, Error};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::commands::{Change, Shade};
use crate::config::Account;
use crate::gate::{Fault, Gate};
use crate::holds::Permit;
use crate::reading::{self, Body, Meter, Reading, Service};
use crate::search::{Found, Speech, is_served};
use crate::trouble::Trouble;

const PAGE: usize = 10;
const MOST_PAGES: usize = 13;
const MOST_SOCKETS: usize = 10;
const MOST_BEHIND_A_HUB: usize = 64;
const LOG_PAGE: usize = 20;
const MOST_LOG_PAGES: usize = 10;
const EMPTY_LOOKS_THAT_COUNT: u32 = 3;

const SESSION_ENDED: i64 = 9999;

const DIMMER: &str = "smartlife.iot.dimmer";
const BULB: &str = "smartlife.iot.smartbulb.lightingservice";
const STRIP: &str = "smartlife.iot.lightStrip";

#[cfg(not(test))]
const USUAL_KLAP_PORT: u16 = kasa_core::transport::klap::DEFAULT_PORT;
#[cfg(test)]
const USUAL_KLAP_PORT: u16 = 8080;

#[cfg(not(test))]
const REQUEST_TIME: Duration = Duration::from_secs(10);
#[cfg(test)]
const REQUEST_TIME: Duration = Duration::from_secs(2);

enum Link {
    Old(LegacyTransport),
    Klap { transport: KlapTransport, account: Account, gate: Gate },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    Old,
    Single,
    Strip,
    Hub,
}

pub struct Session {
    pub mac: String,
    pub name: String,
    link: Link,
    dialect: Dialect,
    is_metered: bool,
    logs_seen: BTreeMap<String, Seen>,
}

#[derive(Clone, Copy, Debug)]
enum Seen {
    Empty(u32),
    UpTo(Last),
}

#[derive(Clone, Copy, Debug, Default)]
struct Last {
    seconds: i64,
    id: u64,
    latest: i64,
}

struct News {
    entries: Vec<(u64, Value)>,
    seen: Seen,
    is_cut_off: bool,
    is_set_back: bool,
}

#[derive(Debug, Default)]
pub struct Presses {
    pub presses: Vec<Press>,
    pub missed_of: Vec<String>,
    pub set_back_of: Vec<String>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Session({})", self.mac)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Press {
    pub id: String,
    pub seconds: i64,
    pub kind: PressKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PressKind {
    Single,
    Double,
    Rotation(i64),
}

impl Session {
    pub async fn open_without_a_login(found: &Found) -> Result<Session, Trouble> {
        let address = match found.speech {
            Speech::Unknown => SocketAddrV4::new(*found.address.ip(), legacy::DEFAULT_PORT),
            _ => found.address,
        };
        Session::over_old(Link::old(address)).await
    }

    pub async fn open(account: Option<&Account>, found: &Found, permit: Permit) -> Result<Session, Trouble> {
        let address = match found.speech {
            Speech::Unknown => SocketAddrV4::new(*found.address.ip(), USUAL_KLAP_PORT),
            _ => found.address,
        };
        let Some(account) = account else { return Err(without_an_account(address, permit).await) };
        let link = Link::klap(account, address, permit).await?;
        match found.speech {
            Speech::Old | Speech::KlapOld => Session::over_old(link).await,
            Speech::KlapNew => Session::over_new(link).await,
            Speech::Unknown => match link.ask("get_device_info", None).await {
                Ok(_) => Session::over_new(link).await,
                Err(Trouble::Damaged | Trouble::Refused(_)) => Session::over_old(link).await,
                Err(trouble) => Err(trouble),
            },
        }
    }

    async fn over_old(link: Link) -> Result<Session, Trouble> {
        let info = link.ask_old("system", "get_sysinfo", json!({}), None).await?;
        let is_metered = info["feature"].as_str().is_some_and(|feature| feature.contains("ENE"));
        Session::of(link, &info, Dialect::Old, is_metered)
    }

    async fn over_new(link: Link) -> Result<Session, Trouble> {
        let info = link.ask("get_device_info", None).await?;
        let components = link.components().await?;
        let dialect = match components.contains("child_device") {
            true if reading::family(&info).contains("HUB") => Dialect::Hub,
            true => Dialect::Strip,
            false => Dialect::Single,
        };
        Session::of(link, &info, dialect, components.contains("energy_monitoring"))
    }

    fn of(link: Link, info: &Value, dialect: Dialect, is_metered: bool) -> Result<Session, Trouble> {
        let family = reading::family(info);
        if family.starts_with("SMART.TAPO") {
            return Err(Trouble::OtherPlugin);
        }
        if !is_served(family) {
            return Err(Trouble::Unsupported("it is not a plug, strip, switch, dimmer, light or hub".to_owned()));
        }
        let mac = normalised_mac(info).ok_or(Trouble::Damaged)?;
        let name = reading::name(info);
        Ok(Session { mac, name, link, dialect, is_metered, logs_seen: BTreeMap::new() })
    }

    pub fn forwarded(&self) -> Option<usize> {
        match &self.link {
            Link::Klap { gate, .. } => Some(gate.forwarded()),
            Link::Old(_) => None,
        }
    }

    pub async fn renew(&mut self) -> Result<(), Trouble> {
        if let Link::Klap { transport, account, gate } = &mut self.link {
            *transport = sign_in(account, gate).await?;
        }
        Ok(())
    }

    pub async fn read(&self, with_meters: bool) -> Result<Vec<Reading>, Trouble> {
        let with_meters = with_meters && self.is_metered;
        match self.dialect {
            Dialect::Old => {
                let info = self.link.ask_old("system", "get_sysinfo", json!({}), None).await?;
                Trouble::unless_more_than(MOST_SOCKETS, info["children"].as_array().map_or(0, Vec::len))?;
                let reading = self.checked(&info, Reading::of_old(&self.mac, &info))?;
                Ok(vec![self.metered(reading, with_meters).await?])
            }
            Dialect::Single => {
                let info = self.link.ask("get_device_info", None).await?;
                let reading = self.checked(&info, Reading::of_device(&self.mac, &info))?;
                Ok(vec![self.metered(reading, with_meters).await?])
            }
            Dialect::Strip => {
                let info = self.link.ask("get_device_info", None).await?;
                let children = self.link.children(MOST_SOCKETS).await?;
                let reading = self.checked(&info, Reading::of_strip(&self.mac, &info, &children))?;
                Ok(vec![self.metered(reading, with_meters).await?])
            }
            Dialect::Hub => Ok(self.link.children(MOST_BEHIND_A_HUB).await?.iter().filter_map(Reading::of_hub_child).collect()),
        }
    }

    async fn metered(&self, mut reading: Reading, with_meters: bool) -> Result<Reading, Trouble> {
        let Body::Outlet { sockets, meter } = &mut reading.body else { return Ok(reading) };
        if !with_meters {
            return Ok(reading);
        }
        if let [only] = &sockets[..]
            && only.wire_id.is_none()
        {
            *meter = self.meter(None).await?;
            return Ok(reading);
        }
        for socket in sockets.iter_mut() {
            socket.meter = self.meter(socket.wire_id.as_deref()).await?;
        }
        *meter = Meter::sum(sockets.iter().map(|socket| &socket.meter));
        Ok(reading)
    }

    async fn meter(&self, socket: Option<&str>) -> Result<Option<Meter>, Trouble> {
        if self.dialect == Dialect::Old {
            let answer = unless_refused(self.link.ask_old("emeter", "get_realtime", json!({}), socket).await)?;
            return Ok(answer.as_ref().and_then(Meter::of_old));
        }
        let now = unless_refused(self.link.ask_of(socket, "get_emeter_data", None).await)?;
        let usage = unless_refused(self.link.ask_of(socket, "get_energy_usage", None).await)?;
        Ok(Meter::of_new(&now.unwrap_or_default(), &usage.unwrap_or_default()))
    }

    pub async fn presses(&mut self, readings: &[Reading]) -> Presses {
        let mut found = Presses::default();
        for button in readings.iter().filter(|reading| reading.is_online && matches!(reading.body, Body::Button { .. })) {
            let Ok(news) = self.log_after(button).await else { break };
            self.logs_seen.insert(button.id.clone(), news.seen);
            if news.is_set_back {
                found.set_back_of.push(button.name.clone());
            }
            if news.is_cut_off {
                found.missed_of.push(button.name.clone());
            }
            found.presses.extend(news.entries.iter().filter_map(|(_, entry)| press(&button.id, entry)));
        }
        found
    }

    async fn log_after(&self, button: &Reading) -> Result<News, Trouble> {
        let mut last = match self.logs_seen.get(&button.id) {
            Some(Seen::UpTo(last)) => *last,
            seen => {
                let looks = if let Some(Seen::Empty(looks)) = seen { *looks } else { 0 };
                let nothing_from = |seen| News { entries: Vec::new(), seen, is_cut_off: false, is_set_back: false };
                match self.log_page(button, 1, 0).await?.first() {
                    None => return Ok(nothing_from(Seen::Empty(looks.saturating_add(1)))),
                    Some(_) if looks >= EMPTY_LOOKS_THAT_COUNT => Last::default(),
                    Some((id, entry)) => {
                        let seconds = seconds_of(entry);
                        return Ok(nothing_from(Seen::UpTo(Last { seconds, id: *id, latest: seconds })));
                    }
                }
            }
        };
        let mut entries: Vec<(u64, Value)> = Vec::new();
        let mut is_cut_off = true;
        let mut start = 0;
        let mut page = self.log_page(button, LOG_PAGE, start).await?;
        let goes_on = self.goes_on_after(button, last, &page).await?;
        for number in 0..MOST_LOG_PAGES {
            if number > 0 {
                page = self.log_page(button, LOG_PAGE, start).await?;
            }
            let is_fresh = |(number, entry): &(u64, Value)| match goes_on {
                true => *number > last.id,
                false => (seconds_of(entry), *number) > (last.latest, last.id),
            };
            let is_last = page.len() < LOG_PAGE || !page.iter().all(is_fresh);
            start = page.last().map_or(0, |(oldest, _)| oldest.saturating_sub(1));
            entries.extend(std::mem::take(&mut page).into_iter().filter(is_fresh));
            if is_last || start == 0 {
                is_cut_off = false;
                break;
            }
        }
        entries.sort_by_key(|(number, entry)| (if goes_on { 0 } else { seconds_of(entry) }, *number));
        entries.dedup_by_key(|(number, _)| *number);
        let is_set_back = goes_on && entries.iter().any(|(_, entry)| seconds_of(entry) < last.seconds);
        if let Some((id, newest)) = entries.last() {
            let latest = entries.iter().map(|(_, entry)| seconds_of(entry)).max().unwrap_or_default().max(last.latest);
            last = Last { seconds: seconds_of(newest), id: *id, latest };
        }
        Ok(News { entries, seen: Seen::UpTo(last), is_cut_off, is_set_back })
    }

    async fn goes_on_after(&self, button: &Reading, last: Last, newest: &[(u64, Value)]) -> Result<bool, Trouble> {
        let is_the_last = |(id, entry): &(u64, Value)| (*id, seconds_of(entry)) == (last.id, last.seconds);
        if last.id == 0 || newest.iter().any(is_the_last) {
            return Ok(last.id > 0);
        }
        Ok(self.log_page(button, 1, last.id).await?.iter().any(is_the_last))
    }

    async fn log_page(&self, button: &Reading, size: usize, start: u64) -> Result<Vec<(u64, Value)>, Trouble> {
        let page = json!({"page_size": size, "start_id": start});
        let page = unless_refused(self.link.ask_of(Some(&button.wire_id), "get_trigger_logs", Some(page)).await)?;
        let logs = page.as_ref().and_then(|page| page["logs"].as_array()).into_iter().flatten();
        Ok(logs.filter_map(|entry| Some((entry["id"].as_u64()?, entry.clone()))).collect())
    }

    pub async fn send(&self, change: &Change, reading: &Reading) -> Result<(), (usize, Trouble)> {
        match (change, &reading.body) {
            (Change::Sockets(wanted), Body::Outlet { sockets, .. }) => {
                for (done, (number, on)) in wanted.iter().enumerate() {
                    let socket = sockets.iter().find(|socket| socket.number == *number).ok_or((done, Trouble::Damaged))?;
                    self.switch(socket.wire_id.as_deref(), *on).await.map_err(|trouble| (done, trouble))?;
                }
                Ok(())
            }
            (Change::Switch(on), _) => {
                let child = (self.dialect == Dialect::Hub).then_some(reading.wire_id.as_str());
                self.switch(child, *on).await.map_err(|trouble| (0, trouble))
            }
            (Change::Light(shade), Body::Light(light)) => self.shine(*shade, light.service).await,
            (Change::Radiator { target, heats }, _) => {
                let mut done = 0;
                if let Some(heats) = heats {
                    let frost = json!({"frost_protection_on": !heats});
                    self.link.set(Some(&reading.wire_id), frost).await.map_err(|trouble| (0, trouble))?;
                    done += 1;
                }
                if let Some(target) = target {
                    let target = json!({"target_temp": target, "temp_unit": "celsius"});
                    self.link.set(Some(&reading.wire_id), target).await.map_err(|trouble| (done, trouble))?;
                }
                Ok(())
            }
            _ => Err((0, Trouble::Damaged)),
        }
    }

    async fn switch(&self, child: Option<&str>, on: bool) -> Result<(), Trouble> {
        if self.dialect == Dialect::Old {
            let state = json!({"state": i32::from(on)});
            return self.link.ask_old("system", "set_relay_state", state, child).await.map(drop);
        }
        self.link.set(child, json!({"device_on": on})).await
    }

    async fn shine(&self, shade: Shade, service: Service) -> Result<(), (usize, Trouble)> {
        let whole = |outcome: Result<Value, Trouble>| outcome.map(drop).map_err(|trouble| (0, trouble));
        match service {
            Service::New => self.link.set(None, shade.to_wire()).await.map_err(|trouble| (0, trouble)),
            Service::OldBulb => whole(self.link.ask_old(BULB, "transition_light_state", shade.to_old_wire(), None).await),
            Service::OldStrip => whole(self.link.ask_old(STRIP, "set_light_state", shade.to_old_wire(), None).await),
            Service::OldDimmer => {
                let mut done = 0;
                if let Some(brightness) = shade.brightness {
                    let brightness = json!({"brightness": brightness});
                    whole(self.link.ask_old(DIMMER, "set_brightness", brightness, None).await)?;
                    done += 1;
                }
                self.switch(None, shade.on).await.map_err(|trouble| (done, trouble))
            }
        }
    }

    fn checked(&self, info: &Value, reading: Option<Reading>) -> Result<Reading, Trouble> {
        reading.filter(|_| normalised_mac(info).as_deref() == Some(&self.mac)).ok_or(Trouble::Damaged)
    }
}

impl Link {
    fn old(address: SocketAddrV4) -> Link {
        Link::Old(LegacyTransport::new(address.ip().to_string(), address.port(), REQUEST_TIME))
    }

    async fn klap(account: &Account, address: SocketAddrV4, permit: Permit) -> Result<Link, Trouble> {
        let gate = Gate::open(address, permit).await.map_err(|_| Trouble::Unreachable)?;
        let transport = sign_in(account, &gate).await?;
        Ok(Link::Klap { transport, account: account.clone(), gate })
    }

    async fn send(&self, message: &Value) -> Result<Value, Trouble> {
        let message = message.to_string();
        let answer = match self {
            Link::Old(transport) => within(transport.send(&message)).await,
            Link::Klap { transport, gate, .. } => {
                let answer = within(transport.send(&message)).await.ok_or(Trouble::Unreachable)?;
                Some(Ok(answer.map_err(|error| told_by(gate, Trouble::of_request(error)))?))
            }
        };
        let answer = answer.ok_or(Trouble::Unreachable)?.map_err(Trouble::of_request)?;
        serde_json::from_str(&answer).map_err(|_| Trouble::Damaged)
    }

    async fn ask_old(&self, service: &str, method: &str, arguments: Value, child: Option<&str>) -> Result<Value, Trouble> {
        let mut message = json!({service: {method: arguments}});
        if let Some(child) = child {
            message["context"] = json!({"child_ids": [child]});
        }
        let mut answer = self.send(&message).await?;
        let part = answer[service][method].take();
        let codes = [&part["err_code"], &answer[service]["err_code"], &answer["err_code"]];
        if let Some(code) = codes.into_iter().filter_map(Value::as_i64).find(|code| *code != 0) {
            return Err(Trouble::Refused(code));
        }
        if part.is_object() { Ok(part) } else { Err(Trouble::Damaged) }
    }

    async fn ask(&self, method: &str, arguments: Option<Value>) -> Result<Value, Trouble> {
        accept(self.send(&message(method, arguments)).await?)
    }

    async fn ask_of(&self, child: Option<&str>, method: &str, arguments: Option<Value>) -> Result<Value, Trouble> {
        let Some(child) = child else { return self.ask(method, arguments).await };
        let request = json!({"method": "multipleRequest", "params": {"requests": [message(method, arguments)]}});
        let mut answer = self.ask("control_child", Some(json!({"device_id": child, "requestData": request}))).await?;
        let mut answer = accept(answer["responseData"].take())?;
        accept(answer["responses"][0].take())
    }

    async fn set(&self, child: Option<&str>, values: Value) -> Result<(), Trouble> {
        self.ask_of(child, "set_device_info", Some(values)).await.map(drop)
    }

    async fn components(&self) -> Result<BTreeSet<String>, Trouble> {
        let answer = self.ask("component_nego", None).await?;
        let list = answer["component_list"].as_array().ok_or(Trouble::Damaged)?;
        Ok(list.iter().filter_map(|component| component["id"].as_str().map(str::to_owned)).collect())
    }

    async fn children(&self, most: usize) -> Result<Vec<Value>, Trouble> {
        let mut children = Vec::new();
        for page in 0..MOST_PAGES {
            let mut list = self.ask("get_child_device_list", Some(json!({"start_index": page * PAGE}))).await?;
            let Value::Array(part) = list["child_device_list"].take() else { return Err(Trouble::Damaged) };
            let is_last = part.len() < PAGE;
            children.extend(part);
            Trouble::unless_more_than(most, children.len())?;
            if is_last {
                break;
            }
        }
        Ok(children)
    }
}

fn told_by(gate: &Gate, trouble: Trouble) -> Trouble {
    match (trouble, gate.last_fault()) {
        (_, Some(Fault::NoPermit)) => Trouble::NotStored,
        (Trouble::Unreachable | Trouble::Damaged, Some(Fault::NoAnswer)) => Trouble::Unreachable,
        (Trouble::Unreachable | Trouble::Damaged, Some(Fault::UnusableAnswer)) => Trouble::Damaged,
        (trouble, _) => trouble,
    }
}

async fn without_an_account(address: SocketAddrV4, permit: Permit) -> Trouble {
    let Ok(gate) = Gate::open(address, Permit { allows_proofs: false, ..permit }).await else { return Trouble::Unreachable };
    match sign_in(&Account { email: String::new(), password: String::new() }, &gate).await {
        Ok(_) | Err(Trouble::WrongAccount | Trouble::NotStored) => Trouble::NoAccount,
        Err(trouble) => trouble,
    }
}

async fn sign_in(account: &Account, gate: &Gate) -> Result<KlapTransport, Trouble> {
    let credentials = Credentials::new(&account.email, &account.password);
    let (host, port) = (gate.address().ip().to_string(), gate.address().port());
    gate.expect_a_login();
    let login = within(KlapTransport::connect(&host, port, credentials, REQUEST_TIME, false)).await;
    let outcome = login.ok_or(Trouble::Unreachable).and_then(|login| login.map_err(Trouble::of_login));
    outcome.map_err(|trouble| match told_by(gate, trouble) {
        Trouble::LoginRefused => Trouble::LoginRefused,
        Trouble::NotStored => Trouble::NotStored,
        _ if gate.has_lost_an_answer_to_a_proof() => Trouble::LoginCut,
        _ if gate.has_sent_a_proof() => Trouble::LoginFailed,
        trouble => trouble,
    })
}

async fn within<T>(work: impl Future<Output = Result<T, Error>>) -> Option<Result<T, Error>> {
    timeout(REQUEST_TIME, work).await.ok()
}

fn seconds_of(entry: &Value) -> i64 {
    entry["timestamp"].as_i64().unwrap_or(0)
}

fn press(id: &str, entry: &Value) -> Option<Press> {
    let kind = match entry["event"].as_str()? {
        "singleClick" => PressKind::Single,
        "doubleClick" => PressKind::Double,
        "rotation" => PressKind::Rotation(entry["params"]["rotate_deg"].as_i64()?),
        _ => return None,
    };
    Some(Press { id: id.to_owned(), seconds: entry["timestamp"].as_i64()?, kind })
}

fn message(method: &str, arguments: Option<Value>) -> Value {
    let mut message = json!({"method": method});
    if let Some(arguments) = arguments {
        message["params"] = arguments;
    }
    message
}

fn accept(mut answer: Value) -> Result<Value, Trouble> {
    match answer["error_code"].as_i64() {
        Some(0) => Ok(answer["result"].take()),
        None if answer["responses"].is_array() => Ok(answer),
        None if answer["result"].is_object() => Ok(answer["result"].take()),
        Some(SESSION_ENDED) => Err(Trouble::SessionEnded),
        Some(code) => Err(Trouble::Refused(code)),
        None => Err(Trouble::Damaged),
    }
}

fn normalised_mac(info: &Value) -> Option<String> {
    let mac = info["mac"].as_str().or(info["mic_mac"].as_str())?;
    let mac: String = mac.chars().filter(char::is_ascii_hexdigit).collect();
    (mac.len() == 12).then(|| mac.to_ascii_lowercase())
}

fn unless_refused<T>(answer: Result<T, Trouble>) -> Result<Option<T>, Trouble> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(Trouble::Refused(_) | Trouble::Damaged) => Ok(None),
        Err(trouble) => Err(trouble),
    }
}
