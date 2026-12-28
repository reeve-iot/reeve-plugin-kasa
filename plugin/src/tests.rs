use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kasa_simulator::{Login, Model, Obedience, Options, Simulator};
use reeve_plugin::harness::{Harness, Instance};
use reeve_plugin::records::ConnectionHeldResponse;
use reeve_plugin::{Error, Result, codes};
use serde_json::{Value, json};

use crate::kasa;

const EMAIL: &str = "Owner@example.com";
const PASSWORD: &str = "correct horse";
const PATIENCE: Duration = Duration::from_secs(20);
const MAC: &str = "5C-62-8B-01-02-03";
const ID: &str = "kasa-5c628b010203";

fn plugin() -> Harness {
    plugin_that_may_connect(Arc::new(AtomicBool::new(true)))
}

type Stored = Arc<Mutex<BTreeMap<String, String>>>;

fn plugin_that_may_connect(may: Arc<AtomicBool>) -> Harness {
    plugin_that_remembers(may, Stored::default())
}

fn plugin_that_remembers(may: Arc<AtomicBool>, stored: Stored) -> Harness {
    let harness = Harness::new(kasa());
    for operation in ["connection.acquire", "connection.is_owned"] {
        let may = may.clone();
        harness.answer(operation, move |_: Value| Ok(ConnectionHeldResponse::new(may.load(Ordering::SeqCst))));
    }
    harness.answer("host.info", |(): ()| {
        Ok(json!({
            "scope": "Instance", "replicaId": "a", "isMultiReplica": true, "grantedPermissions": [], "allDeviceTypes": false,
            "deviceTypes": [], "services": [], "instanceId": "00000000-0000-0000-0000-000000000001",
        }))
    });
    let kept = stored.clone();
    harness.answer("storage.read.open", move |request: Value| {
        let kept = kept.lock().unwrap().get(request["key"].as_str().unwrap()).cloned();
        Ok(json!({"found": kept.is_some(), "data": kept.unwrap_or_default(), "end": true}))
    });
    harness.answer("storage.put", move |request: Value| {
        let text = |name: &str| request[name].as_str().unwrap().to_owned();
        stored.lock().unwrap().insert(text("key"), text("data"));
        Ok(json!(null))
    });
    harness
}

fn address() -> Ipv4Addr {
    static NEXT: AtomicU8 = AtomicU8::new(1);
    let [_, _, high, low] = std::process::id().to_be_bytes();
    Ipv4Addr::new(127, high | 0x80, low, NEXT.fetch_add(1, Ordering::Relaxed))
}

fn simulate(model: Model) -> Simulator {
    simulate_with(model, |_| {})
}

fn simulate_with(model: Model, adjust: impl FnOnce(&mut Options)) -> Simulator {
    let mut options = Options {
        model,
        login: if model.is_old() { Login::None } else { Login::Klap },
        username: EMAIL.into(),
        password: PASSWORD.into(),
        nickname: "Desk".into(),
        mac: MAC.into(),
        address: address(),
        port: 0,
        answers_discovery: true,
        speaks_the_old_protocol: model.is_old(),
    };
    adjust(&mut options);
    Simulator::start(options).unwrap()
}

fn configured(devices: &[&Simulator]) -> Value {
    let addresses: Vec<String> = devices.iter().map(|device| device.address().to_string()).collect();
    json!({"email": EMAIL, "password": PASSWORD, "discovery": "listed", "addresses": addresses.join(","), "pollSeconds": "2"})
}

fn configured_slowly(device: &Simulator) -> Value {
    let mut fields = configured(&[device]);
    fields["pollSeconds"] = json!("3600");
    fields
}

fn wait(harness: &Harness, operation: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        if let Some(found) = harness.asked::<Value>(operation).into_iter().rev().find(&wanted) {
            return found;
        }
        assert!(start.elapsed() < PATIENCE, "{operation}: {:?}\n{:?}", harness.asked::<Value>(operation), harness.log());
        std::thread::yield_now();
    }
}

fn description(harness: &Harness, id: &str) -> Value {
    wait(harness, "device.discovered", |request| request["device"]["sourceId"] == id)["device"].clone()
}

fn state(harness: &Harness, id: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    wait(harness, "device.state", |request| request["sourceId"] == id && wanted(&request["state"]))["state"].clone()
}

fn availability(harness: &Harness, id: &str, online: bool) {
    wait(harness, "device.availability", |request| request["sourceId"] == id && request["online"] == online);
}

fn poll(instance: &Instance) {
    instance.call::<_, ()>("input.resync", &()).unwrap();
}

fn command(instance: &Instance, id: &str, kind: &str, values: Value) -> Result<()> {
    instance.call("input.command", &json!({"sourceId": id, "command": {"deviceType": kind, "values": values}}))
}

fn toggle(key: &str, on: bool) -> Value {
    json!([{"key": key, "kind": "Toggle", "boolValue": on}])
}

fn switch_socket(instance: &Instance, on: bool) -> Result<()> {
    command(instance, ID, "Outlet", toggle("outlet.channels[1].isOn", on))
}

fn number(key: &str, number: f64) -> Value {
    json!([{"key": key, "kind": "Number", "numberValue": number}])
}

fn health(instance: &Instance) -> (String, String) {
    let report: Value = instance.call("health.get", &()).unwrap();
    let text = |name: &str| report[name].as_str().unwrap_or_default().to_owned();
    (text("status"), text("message"))
}

fn wait_health(instance: &Instance, wanted: &str) -> (String, String) {
    let start = Instant::now();
    loop {
        let (status, message) = health(instance);
        if message.contains(wanted) {
            return (status, message);
        }
        assert!(start.elapsed() < PATIENCE, "{wanted}: {status}: {message}");
        std::thread::yield_now();
    }
}

fn wait_until(what: &str, is_true: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_true() {
        assert!(start.elapsed() < PATIENCE, "{what}");
        std::thread::yield_now();
    }
}

fn sets(device: &Simulator) -> usize {
    device.commands()
}

fn searches(harness: &Harness, instance: &Instance, device: &Simulator, count: usize) {
    let _ = harness;
    for _ in 0..count {
        let seen = device.queries();
        poll(instance);
        wait_until("another search reaches the device", || device.queries() > seen);
    }
}

fn refusal(outcome: Result<()>) -> Error {
    outcome.expect_err("the command fails")
}

#[test]
fn a_change_at_the_device_is_reported() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |state| state["channels"][0]["isOn"] == false);

    device.face().info["device_on"] = json!(true);

    state(&harness, ID, |state| state["channels"][0]["isOn"] == true);
}

#[test]
fn a_command_with_one_unusable_value_sends_nothing() {
    let device = simulate(Model::WhiteBulb);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);

    let values = json!([
        {"key": "light.brightness", "kind": "Number", "numberValue": 20},
        {"key": "light.colorTemperature", "kind": "Number", "numberValue": 3000},
    ]);
    assert_eq!(refusal(command(&instance, ID, "Light", values)).code(), Some(codes::NOT_SUPPORTED));
    assert_eq!(refusal(command(&instance, ID, "Light", json!([]))).code(), Some(codes::INVALID_ARGUMENT));

    assert_eq!(sets(&device), 0);
}

const MOTION: &str = "kasa-802e000000000000000000000000000000000001";
const DOOR: &str = "kasa-802e000000000000000000000000000000000002";
const LEAK: &str = "kasa-802e000000000000000000000000000000000003";
const CELLAR: &str = "kasa-802e000000000000000000000000000000000004";
const RADIATOR: &str = "kasa-802e000000000000000000000000000000000005";
const BUTTON: &str = "kasa-802e000000000000000000000000000000000006";
const CEILING: &str = "kasa-802e000000000000000000000000000000000007";

#[test]
fn the_sensors_of_a_hub_are_devices_of_their_own() {
    let hub = simulate(Model::Hub);
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    assert_eq!(description(&harness, DOOR)["friendlyName"], "Front door");
    let cellar = state(&harness, CELLAR, |_| true);
    assert_eq!(
        (&cellar["temperature"], &cellar["humidity"], &cellar["batteryLevel"]),
        (&json!(18.4), &json!(61.0), &json!(80.0))
    );
    assert_eq!(state(&harness, LEAK, |_| true)["leakDetected"], false);

    hub.face().child("Front door")["open"] = json!(true);
    hub.face().child("Hall motion")["detected"] = json!(true);
    hub.face().child("Washing machine")["water_leak_status"] = json!("water_leak");
    hub.face().child("Cellar")["at_low_battery"] = json!(true);

    state(&harness, DOOR, |state| state["contactOpen"] == true);
    state(&harness, MOTION, |state| state["motionDetected"] == true);
    state(&harness, LEAK, |state| state["leakDetected"] == true);
    state(&harness, CELLAR, |state| state["batteryLow"] == true);
}

#[test]
fn a_radiator_valve_and_a_switch_behind_a_hub_take_commands() {
    let hub = simulate(Model::Hub);
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    let valve = state(&harness, RADIATOR, |_| true);
    assert_eq!(
        (&valve["targetTemperature"], &valve["mode"], &valve["runningState"]),
        (&json!(21.0), &json!("heat"), &json!("heat"))
    );

    command(&instance, RADIATOR, "Climate", number("climate.targetTemperature", 18.0)).unwrap();
    let off = json!([{"key": "climate.mode", "kind": "Enum", "tokenValue": "system_off"}]);
    command(&instance, RADIATOR, "Climate", off).unwrap();
    command(&instance, CEILING, "Switch", toggle("switch.channels[1].isOn", true)).unwrap();

    assert_eq!(hub.face().child("Radiator")["target_temp"], 18);
    state(&harness, RADIATOR, |state| state["mode"] == "system_off" && state["targetTemperature"] == 18.0);
    assert_eq!(hub.face().child("Ceiling light")["device_on"], true);
}

#[test]
fn only_presses_after_the_start_become_events() {
    let hub = simulate(Model::Hub);
    let press = |id: u64, event: &str| json!({"id": id, "timestamp": 1_800_000_000 + id, "eventId": "x", "event": event});
    hub.face().logs.push(press(7, "singleClick"));
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    state(&harness, BUTTON, |_| true);
    wait_until("the log is read", || hub.requests().iter().any(|request| request.contains("get_trigger_logs")));

    hub.face().logs.extend([press(8, "doubleClick"), press(9, "singleClick")]);

    let last = wait(&harness, "device.event", |request| request["event"]["eventType"] == "button.singleClick");
    assert_eq!((&last["sourceId"], &last["event"]["occurredAtUtc"]), (&json!(BUTTON), &json!("2027-01-15T08:00:09Z")));
    let types: Vec<Value> =
        harness.asked::<Value>("device.event").iter().map(|request| request["event"]["eventType"].clone()).collect();
    assert_eq!(types, ["button.doubleClick", "button.singleClick"]);
}

#[test]
fn a_sensor_out_of_reach_of_its_hub_is_offline_alone() {
    let hub = simulate(Model::Hub);
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    state(&harness, CEILING, |_| true);

    hub.face().child("Ceiling light")["status"] = json!("offline");

    availability(&harness, CEILING, false);
    let refused = refusal(command(&instance, CEILING, "Switch", toggle("switch.channels[1].isOn", true)));
    assert!(refused.message().contains("not sent"), "{refused}");
    hub.face().child("Ceiling light")["status"] = json!("online");
    availability(&harness, CEILING, true);
    assert!(!harness.asked::<Value>("device.availability").iter().any(|request| request["sourceId"] != CEILING));
}

#[test]
fn a_device_that_goes_away_is_offline_alone_and_comes_back() {
    let device = simulate(Model::NewPlug);
    let other = simulate_with(Model::NewPlug, |options| options.mac = "5C-62-8B-01-02-04".into());
    let harness = plugin();
    let instance = harness.create(configured(&[&device, &other]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    state(&harness, "kasa-5c628b010204", |_| true);

    device.power_off();
    availability(&harness, ID, false);
    let refused = refusal(switch_socket(&instance, true));
    assert!(refused.message().contains("does not answer") && refused.message().contains("not sent"), "{refused}");
    other.face().info["device_on"] = json!(true);
    state(&harness, "kasa-5c628b010204", |state| state["channels"][0]["isOn"] == true);

    device.power_on().unwrap();
    availability(&harness, ID, true);
    switch_socket(&instance, true).unwrap();
}

#[test]
fn a_device_at_a_new_address_is_the_same_device() {
    let before = simulate(Model::NewPlug);
    let after = simulate(Model::NewPlug);
    after.power_off();
    let harness = plugin();
    let instance = harness.create(configured(&[&before, &after]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);

    before.power_off();
    availability(&harness, ID, false);
    after.power_on().unwrap();
    availability(&harness, ID, true);
    switch_socket(&instance, true).unwrap();

    assert_eq!(after.face().info["device_on"], true);
}

#[test]
fn a_command_without_an_answer_may_have_been_carried_out() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    device.drop_the_connection_after_a_command();

    let failure = refusal(switch_socket(&instance, true));

    assert_eq!(failure.code(), Some(codes::TIMEOUT));
    assert!(failure.message().contains("may have been carried out"), "{failure}");
    assert_eq!(device.face().info["device_on"], true);
}

#[test]
fn only_the_holder_contacts_devices_and_the_others_hand_commands_over() {
    let device = simulate(Model::NewPlug);
    let may = Arc::new(AtomicBool::new(false));
    let harness = plugin_that_may_connect(may.clone());
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    harness.wait_asked::<Value>("connection.acquire", 3);

    switch_socket(&instance, true).unwrap();
    assert_eq!(harness.wait_asked::<Value>("connection.command", 1)[0]["sourceId"], ID);
    assert_eq!((device.queries(), device.login_attempts()), (0, 0));

    may.store(true, Ordering::SeqCst);
    state(&harness, ID, |_| true);
    may.store(false, Ordering::SeqCst);
    wait_health(&instance, "Waiting for the connections");
    let reported = harness.asked::<Value>("device.state").len();
    device.face().info["device_on"] = json!(true);
    let asked = harness.asked::<Value>("connection.acquire").len();
    harness.wait_asked::<Value>("connection.acquire", asked + 5);
    assert_eq!(harness.asked::<Value>("device.state").len(), reported);
    assert!(harness.asked::<Value>("device.availability").is_empty());
}

#[test]
fn a_device_served_before_that_is_off_at_the_start_is_offline() {
    let device = simulate(Model::NewPlug);
    device.power_off();
    let harness = plugin();
    let stored = json!({"5c628b010203": {"name": "Desk", "day": 9_999_999}, "5c628b010299": {"name": "Old", "day": 1}});
    harness.answer("storage.read.open", move |request: Value| {
        let is_served = request["key"].as_str().unwrap().starts_with("served/");
        Ok(json!({"found": is_served, "data": STANDARD.encode(stored.to_string()), "end": true}))
    });
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    availability(&harness, ID, false);
    assert_eq!(harness.asked::<Value>("device.availability").len(), 1);

    device.power_on().unwrap();
    availability(&harness, ID, true);
    let kept = wait(&harness, "storage.put", |request| request["key"].as_str().unwrap().starts_with("served/"));
    let kept = STANDARD.decode(kept["data"].as_str().unwrap()).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&kept).unwrap().as_object().unwrap().len(), 1);
}

#[test]
fn stopping_ends_a_command_under_way() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    device.face().obedience = Obedience::Ignores;
    let request = json!({"sourceId": ID, "command": {"deviceType": "Outlet", "values": toggle("outlet.channels[1].isOn", true)}});
    let running = instance.begin::<_, ()>("input.command", &request);
    wait_until("the command is sent", || sets(&device) == 1);

    instance.stop().unwrap();

    let failure = refusal(running.wait());
    assert_eq!(failure.code(), Some(codes::TIMEOUT));
}

#[test]
fn nothing_the_plugin_says_carries_the_account() {
    let device = simulate(Model::NewPlug);
    let stranger = simulate_with(Model::NewPlug, |options| options.password = "another".into());
    let harness = plugin();
    let instance = harness.create(configured(&[&device, &stranger]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    let (_, message) = wait_health(&instance, "rejected");

    let said = format!("{message} {:?} {:?}", harness.log(), harness.asked::<Value>("device.discovered"));
    assert!(!said.contains(PASSWORD) && !said.contains(EMAIL), "{said}");
}

#[test]
fn another_device_at_the_address_is_served_as_itself() {
    let before = simulate(Model::NewPlug);
    let moved = simulate(Model::NewPlug);
    moved.power_off();
    let harness = plugin();
    let instance = harness.create(configured(&[&before, &moved]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    before.power_off();
    let after = simulate_with(Model::NewPlug, |options| {
        options.mac = "5C-62-8B-01-02-04".into();
        options.address = before.address();
        options.port = before.port();
    });

    state(&harness, "kasa-5c628b010204", |_| true);
    availability(&harness, ID, false);
    refusal(switch_socket(&instance, true));
    moved.power_on().unwrap();
    availability(&harness, ID, true);
    switch_socket(&instance, true).unwrap();

    assert_eq!((&moved.face().info["device_on"], &after.face().info["device_on"]), (&json!(true), &json!(false)));
}

#[test]
fn a_button_without_a_log_costs_the_others_no_press() {
    let hub = simulate(Model::Hub);
    let mut second = hub.face().child("Bedside button").clone();
    second["device_id"] = json!("802E000000000000000000000000000000000008");
    hub.face().refuses_logs_of = Some(second["device_id"].clone());
    hub.face().children.push(second);
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    wait_until("the empty log is read often enough", || log_reads(&hub) >= 8);

    hub.face().logs.push(json!({"id": 1, "timestamp": 1_800_000_001, "eventId": "x", "event": "singleClick"}));

    let pressed = wait(&harness, "device.event", |_| true);
    assert_eq!(pressed["sourceId"], BUTTON);
}

#[test]
fn a_plug_is_found_described_and_switched_over_every_protocol() {
    for (model, login) in [
        (Model::Plug, Login::None),
        (Model::Plug, Login::FirstKlap),
        (Model::Plug, Login::MixedKlap),
        (Model::Plug, Login::Klap),
        (Model::NewPlug, Login::Klap),
    ] {
        let device = simulate_with(model, |options| {
            options.login = login;
            options.speaks_the_old_protocol = login == Login::None;
        });
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        let described = description(&harness, ID);
        assert_eq!((&described["deviceKind"], &described["friendlyName"]), (&json!("outlet"), &json!("Desk")));
        assert_eq!(state(&harness, ID, |_| true)["channels"][0]["isOn"], false);

        switch_socket(&instance, true).unwrap();

        assert_eq!(device.commands(), 1, "{model:?} {login:?}");
        state(&harness, ID, |state| state["channels"][0]["isOn"] == true);
        assert_eq!(wait_health(&instance, "device"), ("Healthy".into(), "1 device.".into()));
        instance.stop().unwrap();
    }
}

#[test]
fn meters_are_read_in_canonical_units() {
    for (model, energy) in [(Model::MeteredPlug, 7300.0), (Model::NewMeteredPlug, 512.0)] {
        let device = simulate(model);
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();

        let power = state(&harness, ID, |_| true)["power"].clone();
        assert_eq!(power, json!({"power": 98.5, "voltage": 230.4, "current": 0.435, "energy": energy}));
        assert_eq!(description(&harness, ID)["energyKWh"]["unit"], "Wh");
        instance.stop().unwrap();
    }
}

#[test]
fn a_meter_that_reports_whole_units_reads_the_same() {
    let device = simulate(Model::MeteredPlug);
    device.face().meter = json!({"current": 0.435, "voltage": 230.4, "power": 98.5, "total": 7.3, "err_code": 0});
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    let power = state(&harness, ID, |_| true)["power"].clone();
    assert_eq!(power, json!({"power": 98.5, "voltage": 230.4, "current": 0.435, "energy": 7300.0}));
}

#[test]
fn only_the_named_socket_of_an_old_strip_switches_and_the_strip_sums_its_meters() {
    let device = simulate(Model::PowerStrip);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    let first = state(&harness, ID, |_| true);
    assert_eq!((&first["power"]["power"], &first["power"]["voltage"]), (&json!(591.0), &json!(230.4)));

    command(&instance, ID, "Outlet", toggle("outlet.channels[3].isOn", true)).unwrap();

    let sockets = device.face().info["children"].clone();
    let on: Vec<bool> = sockets.as_array().unwrap().iter().map(|socket| socket["state"] == 1).collect();
    assert_eq!(on, [false, false, true, false, false, false]);
    let refused = refusal(command(&instance, ID, "Outlet", toggle("outlet.channels[7].isOn", true)));
    assert_eq!(refused.code(), Some(codes::NOT_SUPPORTED));
}

#[test]
fn only_the_named_socket_of_a_new_strip_switches() {
    let device = simulate(Model::NewPowerStrip);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);

    command(&instance, ID, "Outlet", toggle("outlet.channels[2].isOn", true)).unwrap();

    let on: Vec<bool> = device.face().children.iter().map(|socket| socket["device_on"] == true).collect();
    assert_eq!(on, [false, true]);
}

#[test]
fn wall_switches_and_dimmers_are_switches_and_lights() {
    for (wall, dimmer) in [(Model::WallSwitch, Model::Dimmer), (Model::NewWallSwitch, Model::NewDimmer)] {
        let wall = simulate(wall);
        let dimmer = simulate_with(dimmer, |options| options.mac = "5C-62-8B-01-02-04".into());
        let harness = plugin();
        let instance = harness.create(configured(&[&wall, &dimmer]));
        instance.start().unwrap();
        state(&harness, ID, |_| true);
        state(&harness, "kasa-5c628b010204", |state| state["brightness"] == 50);

        command(&instance, ID, "Switch", toggle("switch.channels[1].isOn", true)).unwrap();
        command(&instance, "kasa-5c628b010204", "Light", number("light.brightness", 0.2)).unwrap();

        state(&harness, "kasa-5c628b010204", |state| state["brightness"] == 1 && state["isOn"] == true);
        assert_eq!(dimmer.face().info["brightness"], 1);
        assert_eq!(wall.commands(), 1);
        instance.stop().unwrap();
    }
}

#[test]
fn colour_and_white_replace_each_other() {
    for model in [Model::Bulb, Model::LightStrip] {
        let device = simulate(model);
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        let first = state(&harness, ID, |_| true);
        assert_eq!((&first["isOn"], &first["colorTemperature"], &first["color"]), (&json!(false), &json!(2700), &Value::Null));

        let blue = json!([{"key": "light.color", "kind": "Color", "colorValue": {"red": 0, "green": 0, "blue": 255}}]);
        command(&instance, ID, "Light", blue).unwrap();
        let shown = state(&harness, ID, |state| state["color"]["blue"] == 255);
        assert_eq!((&shown["isOn"], &shown["colorTemperature"]), (&json!(true), &Value::Null));

        command(&instance, ID, "Light", number("light.colorTemperature", 99_999.0)).unwrap();
        let shown = state(&harness, ID, |state| state["colorTemperature"] == 9000);
        assert_eq!(shown["color"], Value::Null);
        instance.stop().unwrap();
    }
}

#[test]
fn a_wrong_password_is_named_and_not_tried_again() {
    let device = simulate_with(Model::NewPlug, |options| options.password = "another".into());
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    let (status, message) = wait_health(&instance, "rejected the TP-Link account");
    assert_eq!(status, "Degraded");
    assert!(message.contains(&device.address().to_string()), "{message}");

    searches(&harness, &instance, &device, 3);

    assert_eq!(device.login_attempts(), 1);
}

#[test]
fn a_refused_login_names_third_party_compatibility() {
    let device = simulate(Model::NewPlug);
    device.forbid_klap(true);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    wait_health(&instance, "Third-Party Compatibility");
}

#[test]
fn without_an_account_old_devices_work_and_the_others_ask_for_one() {
    let old = simulate(Model::Plug);
    let new = simulate_with(Model::NewPlug, |options| options.mac = "5C-62-8B-01-02-04".into());
    let harness = plugin();
    let mut fields = configured(&[&old, &new]);
    fields["email"] = json!("");
    fields["password"] = json!("");
    let instance = harness.create(fields);
    instance.start().unwrap();

    switch_known(&harness, &instance);
    wait_health(&instance, "enter the e-mail and the password");
    assert!(new.received().is_empty());
}

fn switch_known(harness: &Harness, instance: &Instance) {
    state(harness, ID, |_| true);
    switch_socket(instance, true).unwrap();
}

#[test]
fn a_session_that_ended_is_renewed_and_the_command_carried_out_once() {
    for model in [Model::Plug, Model::NewPlug] {
        let device = simulate_with(model, |options| {
            options.login = Login::Klap;
            options.speaks_the_old_protocol = false;
        });
        let harness = plugin();
        let instance = harness.create(configured_slowly(&device));
        instance.start().unwrap();
        state(&harness, ID, |_| true);
        let attempts = device.login_attempts();
        device.forget_sessions();

        switch_socket(&instance, true).unwrap();

        assert_eq!((device.commands(), device.login_attempts()), (1, attempts + 1));
    }
}

#[test]
fn a_login_that_fails_during_a_command_is_not_repeated() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured_slowly(&device));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    let attempts = device.login_attempts();
    device.forget_sessions();
    device.forbid_klap(true);

    for _ in 0..3 {
        let refused = refusal(switch_socket(&instance, true));
        assert!(refused.message().contains("not sent"), "{refused}");
    }

    assert_eq!((device.commands(), device.login_attempts()), (0, attempts + 1));
    availability(&harness, ID, false);
}

#[test]
fn a_login_that_fails_while_a_command_is_confirmed_is_not_repeated() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured_slowly(&device));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    let attempts = device.login_attempts();
    device.forbid_klap(true);
    device.end_sessions_after_a_command();

    let failure = refusal(switch_socket(&instance, true));

    assert_eq!(failure.code(), Some(codes::TIMEOUT));
    assert!(failure.message().contains("may have been carried out"), "{failure}");
    assert_eq!((device.commands(), device.login_attempts()), (1, attempts + 1));
}

#[test]
fn a_command_is_done_only_when_the_device_shows_it() {
    for model in [Model::Plug, Model::NewPlug] {
        let device = simulate(model);
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        state(&harness, ID, |_| true);

        device.face().obedience = Obedience::Ignores;
        let ignored = refusal(switch_socket(&instance, true));
        assert_eq!(ignored.code(), Some(codes::TIMEOUT));
        assert!(ignored.message().contains("does not show"), "{ignored}");

        device.face().obedience = Obedience::Refuses;
        let refused = refusal(switch_socket(&instance, true));
        assert_eq!(refused.code(), Some(codes::FAILED));
        assert!(refused.message().contains("not carried out"), "{refused}");
        instance.stop().unwrap();
    }
}

#[test]
fn a_strip_that_stops_halfway_says_how_far_it_came() {
    let device = simulate(Model::PowerStrip);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    device.refuse_commands_after(1);

    let values = json!([
        {"key": "outlet.channels[1].isOn", "kind": "Toggle", "boolValue": true},
        {"key": "outlet.channels[2].isOn", "kind": "Toggle", "boolValue": true},
    ]);
    let failure = refusal(command(&instance, ID, "Outlet", values));

    assert_eq!(failure.code(), Some(codes::TIMEOUT));
    assert!(failure.message().contains("1 of 2 parts"), "{failure}");
}

#[test]
fn a_device_that_returns_is_signed_in_to_once() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    for round in 1..=3 {
        let reports = harness.asked::<Value>("device.availability").len();
        device.power_off();
        harness.wait_asked::<Value>("device.availability", reports + 1);
        device.power_on().unwrap();
        harness.wait_asked::<Value>("device.availability", reports + 2);
        assert_eq!(device.login_attempts(), 1 + round);
    }
}

const LOGIN_PATHS: [&str; 3] = ["/app/handshake1", "/app/handshake2", "/app/request"];

#[test]
fn a_device_that_offers_only_tpap_is_never_contacted() {
    let device = simulate_with(Model::NewPlug, |options| options.login = Login::Tpap);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    wait_health(&instance, "Third-Party Compatibility on");
    searches(&harness, &instance, &device, 3);

    assert_eq!(device.received(), []);
}

#[test]
fn a_device_that_changes_to_tpap_is_never_spoken_to_in_it() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);

    device.forbid_klap(true);
    device.forget_sessions();
    device.announce_as(Login::Tpap);
    availability(&harness, ID, false);
    wait_health(&instance, "does not offer a login");
    searches(&harness, &instance, &device, 3);
    assert!(device.received().iter().all(|(path, _)| LOGIN_PATHS.contains(&path.as_str())), "{:?}", device.received());

    device.forbid_klap(false);
    device.announce_as(Login::Klap);
    availability(&harness, ID, true);
}

#[test]
fn a_device_with_another_account_learns_nothing_but_a_random_seed() {
    let device = simulate_with(Model::NewPlug, |options| options.password = "guessed".into());
    let mut seeds = Vec::new();
    for _ in 0..2 {
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        wait_health(&instance, "rejected");
        instance.stop().unwrap();
    }
    for (path, body) in device.received() {
        assert_eq!((path.as_str(), body.len()), ("/app/handshake1", 16));
        seeds.push(body);
    }

    assert_eq!(seeds.len(), 2);
    assert_ne!(seeds[0], seeds[1]);
}

#[test]
fn a_tapo_device_is_left_to_the_other_plugin() {
    let device = simulate(Model::TapoPlug);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    wait_health(&instance, "use the plugin TP-Link Tapo");

    assert_eq!(device.received(), []);
}

#[test]
fn a_listed_device_whose_announcement_is_lost_is_found_by_its_ports() {
    let old = simulate_with(Model::Plug, |options| options.answers_discovery = false);
    let new = simulate_with(Model::NewPlug, |options| {
        options.answers_discovery = false;
        options.port = 8080;
        options.mac = "5C-62-8B-01-02-04".into();
    });
    let tapo = simulate_with(Model::TapoPlug, |options| {
        options.answers_discovery = false;
        options.port = 8080;
    });
    let harness = plugin();
    let instance = harness.create(configured(&[&old, &new, &tapo]));
    instance.start().unwrap();

    state(&harness, ID, |_| true);
    state(&harness, "kasa-5c628b010204", |_| true);
    wait_health(&instance, "use the plugin TP-Link Tapo");
}

#[test]
fn a_device_with_a_blank_account_gets_nothing_made_from_the_configured_one() {
    let device = simulate_with(Model::NewPlug, |options| {
        options.username = String::new();
        options.password = String::new();
    });
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    switch_socket(&instance, true).unwrap();

    let handshakes: Vec<String> = device.received().into_iter().map(|(path, _)| path).take(2).collect();
    assert_eq!(handshakes, LOGIN_PATHS[..2]);
    assert_eq!(device.login_attempts(), 1);
    assert!(!device.requests().iter().any(|request| request.contains(EMAIL) || request.contains(PASSWORD)));
}

fn announcement(port: u16) -> Vec<u8> {
    let scheme = json!({"encrypt_type": "KLAP", "http_port": port, "is_support_https": false, "lv": 2});
    let result = json!({
        "device_id": "0", "device_model": "KP125M(US)", "device_type": "SMART.KASAPLUG", "factory_default": false,
        "mac": MAC, "mgt_encrypt_schm": scheme,
    });
    [vec![0; 16], json!({"error_code": 0, "result": result}).to_string().into_bytes()].concat()
}

fn announce(asked: Ipv4Addr, answers_from: Ipv4Addr, port: u16) {
    let is_same = asked == answers_from;
    let asked = UdpSocket::bind((asked, 20002)).unwrap();
    let answering = if is_same { asked.try_clone() } else { UdpSocket::bind((answers_from, 20002)) }.unwrap();
    std::thread::spawn(move || {
        while let Ok((_, from)) = asked.recv_from(&mut [0; 2048]) {
            let _ = answering.send_to(&announcement(port), from);
        }
    });
}

struct Host {
    address: Ipv4Addr,
    port: u16,
    visits: Arc<AtomicUsize>,
}

impl Host {
    fn start(address: Ipv4Addr, answer: impl Fn(&mut TcpStream, &str) + Send + 'static) -> Host {
        Host::start_at(address, 0, answer)
    }

    fn start_at(address: Ipv4Addr, port: u16, answer: impl Fn(&mut TcpStream, &str) + Send + 'static) -> Host {
        let listener = TcpListener::bind((address, port)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let visits = Arc::new(AtomicUsize::new(0));
        let counted = visits.clone();
        std::thread::spawn(move || {
            for mut visitor in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let mut request = [0; 4096];
                let size = visitor.read(&mut request).unwrap_or_default();
                answer(&mut visitor, &String::from_utf8_lossy(&request[..size]));
            }
        });
        Host { address, port, visits }
    }

    fn visits(&self) -> usize {
        self.visits.load(Ordering::SeqCst)
    }
}

fn listed(addresses: &[Ipv4Addr]) -> Value {
    let addresses: Vec<String> = addresses.iter().map(ToString::to_string).collect();
    json!({"email": EMAIL, "password": PASSWORD, "discovery": "listed", "addresses": addresses.join(",")})
}

#[test]
fn an_endless_answer_is_cut_off() {
    let sent = Arc::new(AtomicUsize::new(0));
    let (address, counted) = (address(), sent.clone());
    let host = Host::start(address, move |visitor, _| {
        let _ = visitor.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\n\r\n");
        let block = [b' '; 0x10000];
        while visitor.write_all(&block).is_ok() {
            counted.fetch_add(block.len(), Ordering::SeqCst);
        }
    });
    announce(address, address, host.port);
    let harness = plugin();
    let instance = harness.create(listed(&[address]));
    instance.start().unwrap();

    wait_health(&instance, &address.to_string());

    let sent = sent.load(Ordering::SeqCst);
    assert!(host.visits() > 0 && sent < 64 << 20, "{sent} bytes were taken");
}

#[test]
fn a_redirect_is_not_followed() {
    for status in ["302 Found", "307 Temporary Redirect", "103 Early Hints"] {
        let (address, trap_address) = (address(), address());
        let trap = Host::start(trap_address, |_, _| {});
        let trap_port = trap.port;
        let host = Host::start(address, move |visitor, _| {
            let target = format!("http://{trap_address}:{trap_port}/internal/admin");
            let _ = write!(visitor, "HTTP/1.1 {status}\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n");
        });
        announce(address, address, host.port);
        let harness = plugin();
        let instance = harness.create(listed(&[address]));
        instance.start().unwrap();

        wait_health(&instance, &address.to_string());

        assert!(host.visits() > 0);
        assert_eq!(trap.visits(), 0, "{status}");
        instance.stop().unwrap();
    }
}

#[test]
fn an_answer_from_another_address_is_ignored() {
    let (asked, answering) = (address(), address());
    let host = Host::start(answering, |_, _| {});
    announce(asked, answering, host.port);
    let harness = plugin();
    let instance = harness.create(listed(&[asked]));
    instance.start().unwrap();

    let (_, message) = wait_health(&instance, &asked.to_string());

    assert!(!message.contains(&answering.to_string()), "{message}");
    assert_eq!(host.visits(), 0);
}

#[test]
fn a_failed_login_is_remembered_over_restarts_and_by_the_other_replicas() {
    let device = simulate(Model::NewPlug);
    let stored = Stored::default();
    let start = |password: &str, message: &str| {
        let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
        let mut fields = configured(&[&device]);
        fields["password"] = json!(password);
        let instance = harness.create(fields);
        instance.start().unwrap();
        wait_health(&instance, message);
        instance.stop().unwrap();
    };
    start(PASSWORD, "1 device.");
    let salt = STANDARD.encode([0; 16]);
    let empty = json!({"salt": salt, "mark": 0, "closedUntil": 0, "held": {}, "failures": [], "known": {}});
    let (key, _) = holds_in(&stored);
    stored.lock().unwrap().insert(key, STANDARD.encode(empty.to_string()));
    let attempts = device.login_attempts();
    for _ in 0..5 {
        start("wrong", "rejected the TP-Link account");
    }
    assert_eq!(device.login_attempts(), attempts + 1);

    start(PASSWORD, "1 device.");

    assert!(!format!("{:?}", stored.lock().unwrap()).contains(PASSWORD));
}

#[test]
fn a_login_that_fails_after_the_proof_is_not_repeated() {
    for model in [Model::Plug, Model::NewPlug] {
        let device = simulate_with(model, |options| {
            options.login = Login::Klap;
            options.speaks_the_old_protocol = false;
        });
        device.drop_proofs();
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        wait_health(&instance, &device.address().to_string());

        searches(&harness, &instance, &device, 4);

        assert_eq!(device.login_attempts(), 1, "{model:?}");
        instance.stop().unwrap();
    }
}

#[test]
fn a_known_device_that_ends_every_session_is_left_alone() {
    for model in [Model::Plug, Model::NewPlug] {
        let device = simulate_with(model, |options| {
            options.login = Login::Klap;
            options.speaks_the_old_protocol = false;
        });
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        state(&harness, ID, |_| true);
        let attempts = device.login_attempts();

        device.end_every_session();
        availability(&harness, ID, false);
        searches(&harness, &instance, &device, 4);

        assert_eq!(device.login_attempts(), attempts + 1, "{model:?}");
        instance.stop().unwrap();
    }
}

fn press(id: u64, event: &str) -> Value {
    json!({"id": id, "timestamp": 1_800_000_000 + id, "eventId": "x", "event": event})
}

fn events(harness: &Harness) -> Vec<Value> {
    harness.asked::<Value>("device.event").iter().map(|request| request["event"]["occurredAtUtc"].clone()).collect()
}

fn log_reads(hub: &Simulator) -> usize {
    hub.requests().iter().filter(|request| request.contains("get_trigger_logs")).count()
}

fn wait_for_another_look(hub: &Simulator) {
    let seen = log_reads(hub);
    wait_until("the log is read again", || log_reads(hub) >= seen + 2);
}

#[test]
fn old_presses_are_not_replayed_after_an_empty_log() {
    let hub = simulate(Model::Hub);
    let old: Vec<Value> = (1..=20).map(|id| press(id, "singleClick")).collect();
    hub.face().logs = old.clone();
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    wait_until("the log is read", || log_reads(&hub) > 0);

    hub.face().logs.clear();
    wait_for_another_look(&hub);
    hub.face().logs = old;
    wait_for_another_look(&hub);
    hub.face().logs.push(press(21, "doubleClick"));

    let event = wait(&harness, "device.event", |_| true);
    assert_eq!(event["event"]["eventType"], "button.doubleClick");
    assert_eq!(events(&harness).len(), 1);
}

#[test]
fn every_press_of_a_busy_button_arrives() {
    let hub = simulate(Model::Hub);
    hub.face().logs.push(press(1, "singleClick"));
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    wait_until("the log is read", || log_reads(&hub) > 0);

    hub.face().logs.extend((2..=51).map(|id| press(id, "singleClick")));
    wait_until("all presses arrive", || events(&harness).len() >= 50);
    assert_eq!(events(&harness).len(), 50);

    hub.face().logs.extend((52..=400).map(|id| press(id, "singleClick")));
    wait_until("the missed presses are named", || format!("{:?}", harness.log()).contains("older presses are missing"));
    assert_eq!(events(&harness).len(), 250);
}

#[test]
fn an_unknown_entry_costs_only_itself() {
    let hub = simulate(Model::Hub);
    hub.face().logs.push(press(1, "singleClick"));
    let harness = plugin();
    let instance = harness.create(configured(&[&hub]));
    instance.start().unwrap();
    wait_until("the log is read", || log_reads(&hub) > 0);

    hub.face().logs.extend([press(4, "singleClick"), press(6, "tripleClick")]);
    wait_until("the press below arrives", || events(&harness).len() == 1);
    hub.face().logs.extend([press(9, "singleClick"), press(10, "swipe"), press(12, "doubleClick")]);
    wait_until("the presses around arrive", || events(&harness).len() >= 3);

    assert_eq!(events(&harness), ["2027-01-15T08:00:04Z", "2027-01-15T08:00:09Z", "2027-01-15T08:00:12Z"]);
}

#[test]
fn a_name_that_leads_to_this_machine_is_refused() {
    let harness = plugin();
    let mut fields = listed(&[]);
    fields["addresses"] = json!("localhost");
    let instance = harness.create(fields);
    instance.start().unwrap();

    wait_health(&instance, "localhost: this is an address that no device can have");
}

#[test]
fn a_resync_does_not_hurry_the_next_login() {
    let gone = simulate(Model::NewPlug);
    let other = simulate_with(Model::NewPlug, |options| options.mac = "5C-62-8B-01-02-04".into());
    let harness = plugin();
    let instance = harness.create(configured(&[&gone, &other]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    state(&harness, "kasa-5c628b010204", |_| true);
    gone.power_off();
    availability(&harness, ID, false);
    let broken = Host::start_at(gone.address(), gone.port(), |_, _| {});
    wait_until("a login is tried", || broken.visits() > 0);
    let (visits, polls) = (broken.visits(), other.requests().len());

    wait_until("many resyncs reach the devices", || {
        poll(&instance);
        other.requests().len() > polls + 200
    });

    assert!(broken.visits() - visits < 30, "{} logins", broken.visits() - visits);
}

#[test]
fn without_the_storage_permission_no_device_is_signed_in_to() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    harness.answer("storage.read.open", |_: Value| Err::<Value, _>(Error::coded(codes::PERMISSION_DENIED, "no")));
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    let (status, _) = wait_health(&instance, "Grant the permission storage");

    assert_eq!((status.as_str(), device.login_attempts()), ("Degraded", 0));
}

#[test]
fn many_failed_logins_stop_the_search_for_new_devices_only() {
    let known = simulate(Model::NewPlug);
    let old = simulate_with(Model::Plug, |options| options.mac = "5C-62-8B-01-02-04".into());
    let silent = simulate_with(Model::Plug, |options| {
        options.mac = "5C-62-8B-01-02-05".into();
        options.answers_discovery = false;
    });
    let strangers: Vec<Simulator> = (0..12)
        .map(|_| {
            simulate_with(Model::NewPlug, |options| {
                options.password = "guessed".into();
                options.answers_discovery = true;
            })
        })
        .collect();
    let stored = Stored::default();
    let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
    let all: Vec<&Simulator> = [&known, &old, &silent].into_iter().chain(&strangers).collect();
    strangers.iter().chain([&old, &silent]).for_each(Simulator::power_off);
    let instance = harness.create(configured(&all));
    instance.start().unwrap();
    state(&harness, ID, |_| true);

    strangers.iter().for_each(|stranger| stranger.power_on().unwrap());
    wait_health(&instance, "Too many logins failed within half an hour");
    old.power_on().unwrap();
    state(&harness, "kasa-5c628b010204", |_| true);
    silent.power_on().unwrap();
    state(&harness, "kasa-5c628b010205", |_| true);
    searches(&harness, &instance, &known, 4);

    let guesses = || strangers.iter().map(Simulator::login_attempts).sum::<usize>();
    let before = guesses();
    assert_eq!(before, 5);
    switch_socket(&instance, true).unwrap();
    instance.stop().unwrap();

    let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored);
    let instance = harness.create(configured(&all));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    wait_health(&instance, "Too many logins failed within half an hour");
    assert_eq!(guesses(), before);
}

fn holds_in(stored: &Stored) -> (String, Value) {
    let stored = stored.lock().unwrap();
    let (key, data) = stored.iter().find(|(key, _)| key.starts_with("holds/")).expect("the holds are stored");
    (key.clone(), serde_json::from_slice(&STANDARD.decode(data).unwrap()).unwrap())
}

fn rest_of(stored: &Stored) -> u64 {
    let (_, holds) = holds_in(stored);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    holds["held"].as_object().unwrap().values().map(|hold| hold["until"].as_u64().unwrap().saturating_sub(now)).max().unwrap_or(0)
}

#[test]
fn damaged_notes_about_logins_are_named_and_no_device_is_signed_in_to() {
    let device = simulate(Model::NewPlug);
    let stored = Stored::default();
    let start = |message: &str| {
        let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        wait_health(&instance, message);
        instance.stop().unwrap();
    };
    start("1 device.");
    let (proofs, (key, whole)) = (device.proofs(), holds_in(&stored));
    let mut without_salt = whole.clone();
    without_salt.as_object_mut().unwrap().remove("salt");
    let text = whole.to_string();
    for damaged in [&text[..text.len() / 2], "", &without_salt.to_string()] {
        stored.lock().unwrap().insert(key.clone(), STANDARD.encode(damaged));
        start("about failed logins is damaged");
        start("about failed logins is damaged");
    }
    assert_eq!(device.proofs(), proofs);
}

#[test]
fn no_proof_is_sent_while_it_cannot_be_noted() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    harness.answer("storage.put", |_: Value| Err::<Value, _>(Error::coded(codes::FAILED, "full")));
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    wait_health(&instance, "cannot be written");
    searches(&harness, &instance, &device, 3);

    assert_eq!(device.proofs(), 0);
}

#[test]
fn a_stop_while_a_device_thinks_about_a_proof_does_not_lead_to_another_one() {
    let device = simulate(Model::NewPlug);
    device.think_about_proofs();
    let stored = Stored::default();
    for round in 0..4 {
        let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        if round == 0 {
            wait_until("the proof arrives", || device.proofs() == 1);
        } else {
            wait_health(&instance, "the connection broke during the login");
        }
        instance.stop().unwrap();
    }
    assert_eq!(device.proofs(), 1);
    assert!(rest_of(&stored) > 10 * 60);
}

#[test]
fn a_known_device_that_is_cut_off_once_rests_shortly() {
    let device = simulate(Model::NewPlug);
    let stored = Stored::default();
    let start = |message: &str| {
        let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        wait_health(&instance, message);
        instance.stop().unwrap();
    };
    start("1 device.");
    assert_eq!(rest_of(&stored), 0);
    device.think_about_proofs();

    start("the connection broke during the login");
    assert!((1..=60).contains(&rest_of(&stored)));

    let (key, mut holds) = holds_in(&stored);
    holds["held"] = json!({});
    stored.lock().unwrap().insert(key, STANDARD.encode(holds.to_string()));
    start("the connection broke during the login");
    assert!(rest_of(&stored) > 10 * 60);
}

#[test]
fn two_lengths_of_one_answer_are_refused() {
    let address = address();
    let host = Host::start(address, |visitor, _| {
        let _ = visitor.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 40\r\n\r\n{}");
    });
    announce(address, address, host.port);
    let harness = plugin();
    let instance = harness.create(listed(&[address]));
    instance.start().unwrap();

    wait_health(&instance, &format!("{address}: its answer cannot be read"));
}

fn hub_with(logs: Vec<Value>) -> Simulator {
    let hub = simulate(Model::Hub);
    hub.face().logs = logs;
    hub
}

fn start_and_look<'a>(harness: &'a Harness, hub: &Simulator) -> Instance<'a> {
    let instance = harness.create(configured(&[hub]));
    instance.start().unwrap();
    wait_until("the log is read", || log_reads(hub) > 0);
    instance
}

#[test]
fn a_log_that_was_shorter_for_a_while_replays_nothing() {
    let old: Vec<Value> = (1..=100).map(|id| press(id, "singleClick")).collect();
    let hub = hub_with(old.clone());
    let harness = plugin();
    let _instance = start_and_look(&harness, &hub);
    hub.face().logs.truncate(10);
    wait_for_another_look(&hub);
    hub.face().logs = old;
    wait_for_another_look(&hub);

    hub.face().logs.push(press(101, "doubleClick"));

    let event = wait(&harness, "device.event", |_| true);
    assert_eq!(event["event"]["eventType"], "button.doubleClick");
    assert_eq!(events(&harness).len(), 1);
}

#[test]
fn a_log_that_is_empty_once_at_the_start_replays_nothing() {
    let hub = hub_with((1..=30).map(|id| press(id, "singleClick")).collect());
    hub.face().empty_looks_at_logs = 1;
    let harness = plugin();
    let _instance = start_and_look(&harness, &hub);
    wait_for_another_look(&hub);

    hub.face().logs.push(press(31, "doubleClick"));

    let event = wait(&harness, "device.event", |_| true);
    assert_eq!(event["event"]["eventType"], "button.doubleClick");
    assert_eq!(events(&harness).len(), 1);
}

#[test]
fn a_log_that_starts_again_at_one_loses_no_press() {
    let hub = hub_with(vec![press(50, "singleClick")]);
    let harness = plugin();
    let _instance = start_and_look(&harness, &hub);
    let later = json!({"id": 1, "timestamp": 1_800_000_500, "eventId": "x", "event": "doubleClick"});

    hub.face().logs = vec![later];

    assert_eq!(wait(&harness, "device.event", |_| true)["event"]["eventType"], "button.doubleClick");
}

#[test]
fn the_first_press_ever_arrives() {
    let hub = hub_with(Vec::new());
    let harness = plugin();
    let _instance = start_and_look(&harness, &hub);
    wait_for_another_look(&hub);
    wait_for_another_look(&hub);

    hub.face().logs = vec![json!({"id": 1, "timestamp": 1_000, "eventId": "x", "event": "singleClick"})];

    wait(&harness, "device.event", |_| true);
}

#[test]
fn presses_before_the_start_stay_unreported_below_an_unknown_entry() {
    let hub = hub_with(vec![press(1, "singleClick"), press(2, "swipe")]);
    let harness = plugin();
    let _instance = start_and_look(&harness, &hub);
    wait_for_another_look(&hub);

    hub.face().logs.push(press(3, "doubleClick"));

    wait(&harness, "device.event", |_| true);
    assert_eq!(events(&harness), ["2027-01-15T08:00:03Z"]);
}

#[test]
fn a_device_is_signed_in_to_when_its_hold_ends_and_not_with_the_next_search() {
    let device = simulate(Model::NewPlug);
    let stored = Stored::default();
    let start = |message: &str| {
        let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
        let instance = harness.create(configured_slowly(&device));
        instance.start().unwrap();
        wait_health(&instance, message);
        if message != "1 device." {
            wait_health(&instance, "1 device.");
        }
        instance.stop().unwrap();
    };
    start("1 device.");
    let (key, mut holds) = holds_in(&stored);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    holds["held"] = json!({(device.address().to_string()): {"until": now + 4, "why": "cut"}});
    stored.lock().unwrap().insert(key, STANDARD.encode(holds.to_string()));

    start("the connection broke during the login");
}

#[test]
fn a_command_that_never_left_says_that_it_was_not_sent() {
    let device = simulate(Model::NewPlug);
    let harness = plugin();
    let instance = harness.create(configured_slowly(&device));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    device.power_off();

    let failure = refusal(switch_socket(&instance, true));

    assert_eq!(failure.code(), Some(codes::INVALID_OPERATION));
    assert!(failure.message().contains("was not sent"), "{failure}");
}

#[test]
fn presses_arrive_after_the_clock_of_the_hub_was_set_back() {
    let hub = hub_with((1..=30).map(|id| press(id, "singleClick")).collect());
    let harness = plugin();
    let _instance = start_and_look(&harness, &hub);
    let earlier = |id: u64| json!({"id": id, "timestamp": 1_000 + id, "eventId": "x", "event": "doubleClick"});

    hub.face().logs.push(earlier(31));
    wait_until("the first press arrives", || events(&harness).len() == 1);
    hub.face().logs.push(earlier(32));
    wait_until("the second press arrives", || events(&harness).len() == 2);
    wait_for_another_look(&hub);

    let reported = harness.asked::<Value>("device.event");
    assert!(reported.iter().all(|event| event["event"]["eventType"] == "button.doubleClick"));
    let lines = harness.log().iter().filter(|line| format!("{line:?}").contains("was set back")).count();
    assert_eq!(lines, 1);

    let whole = hub.face().logs.clone();
    hub.face().logs.truncate(10);
    wait_for_another_look(&hub);
    hub.face().logs = whole;
    wait_for_another_look(&hub);
    assert_eq!(events(&harness).len(), 2);
}

#[test]
fn a_dimmer_that_takes_the_brightness_but_not_the_switch_says_how_far_it_came() {
    let device = simulate(Model::Dimmer);
    let harness = plugin();
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();
    state(&harness, ID, |_| true);
    device.refuse_commands_after(1);

    let brightness = json!([{"key": "light.brightness", "kind": "Number", "numberValue": 30.0}]);
    let failure = refusal(command(&instance, ID, "Light", brightness));

    assert!(failure.message().contains("1 of 2 parts"), "{failure}");
}

#[test]
fn a_silent_old_device_is_served_while_the_notes_about_logins_are_damaged() {
    let device = simulate_with(Model::Plug, |options| options.answers_discovery = false);
    let stored = Stored::default();
    let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
    let key = "holds/00000000-0000-0000-0000-000000000001".to_owned();
    stored.lock().unwrap().insert(key, STANDARD.encode("junk"));
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    state(&harness, ID, |_| true);
}

#[test]
fn a_silent_device_with_a_login_asks_for_the_account_and_gets_no_proof() {
    for account in [EMAIL, ""] {
        let device = simulate_with(Model::NewPlug, |options| {
            options.answers_discovery = false;
            options.port = 8080;
            options.username = account.into();
            options.password = account.into();
        });
        let harness = plugin();
        let mut fields = configured(&[&device]);
        fields["email"] = json!("");
        fields["password"] = json!("");
        let instance = harness.create(fields);
        instance.start().unwrap();

        wait_health(&instance, "it asks for a login");

        assert_eq!(device.proofs(), 0, "{account:?}");
        instance.stop().unwrap();
    }
}

#[test]
fn a_login_to_a_device_of_the_other_plugin_is_no_failed_one() {
    let device = simulate_with(Model::TapoPlug, |options| {
        options.answers_discovery = false;
        options.port = 8080;
    });
    let stored = Stored::default();
    let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
    let instance = harness.create(configured(&[&device]));
    instance.start().unwrap();

    wait_health(&instance, "use the plugin TP-Link Tapo");

    let (_, holds) = holds_in(&stored);
    assert_eq!((&holds["failures"], &holds["held"], device.proofs()), (&json!([]), &json!({}), 1));
    assert_eq!(holds["known"], json!({}));
}

#[test]
fn a_good_login_with_an_unusable_answer_is_no_failed_one() {
    let device = simulate(Model::NewPlug);
    device.face().info["mac"] = json!(null);
    let stored = Stored::default();
    let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
    let instance = harness.create(configured_slowly(&device));
    instance.start().unwrap();

    wait_health(&instance, "its answer cannot be read");

    assert_eq!((&holds_in(&stored).1["failures"], device.proofs()), (&json!([]), 1));
}

#[test]
fn a_long_name_is_cut_where_it_is_read() {
    let long = "N".repeat(100_000);
    for model in [Model::Plug, Model::NewPlug, Model::PowerStrip, Model::NewPowerStrip] {
        let device = simulate_with(model, |options| options.nickname = long.clone());
        for child in device.face().info["children"].as_array_mut().into_iter().flatten() {
            child["alias"] = json!(long);
        }
        device.face().children.iter_mut().for_each(|child| child["nickname"] = json!(STANDARD.encode(&long)));
        let stored = Stored::default();
        let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();
        state(&harness, ID, |_| true);
        wait_until("the device is remembered", || stored.lock().unwrap().keys().any(|key| key.starts_with("served/")));

        assert_eq!(description(&harness, ID)["friendlyName"], long[..64]);
        device.power_off();
        wait_health(&instance, "it does not answer");

        let is_long = |text: String| text.contains(&long[..65]);
        assert!(!is_long(health(&instance).1) && !is_long(format!("{:?}", harness.log())), "{model:?}");
        assert!(!is_long(format!("{:?}", harness.asked::<Value>("device.discovered"))), "{model:?}");
        let served = stored.lock().unwrap().values().map(|data| STANDARD.decode(data).unwrap().len()).max().unwrap();
        assert!(served < 1_000, "{model:?}: {served}");
        instance.stop().unwrap();
    }
}

#[test]
fn a_device_that_names_more_children_than_any_has_is_not_polled() {
    for model in [Model::PowerStrip, Model::NewPowerStrip, Model::Hub] {
        let device = simulate(model);
        {
            let mut face = device.face();
            let many = |child: &Value, key: &str| -> Vec<Value> {
                (0..100)
                    .map(|number| {
                        let mut child = child.clone();
                        child[key] = json!(format!("80060000000000000000000000000000000000{number:02}"));
                        child["position"] = json!(number + 1);
                        child
                    })
                    .collect()
            };
            if model == Model::PowerStrip {
                let sockets = many(&face.info["children"][0], "id");
                face.info["children"] = json!(sockets);
            } else {
                face.children = many(&face.children[0], "device_id");
            }
        }
        let harness = plugin();
        let instance = harness.create(configured(&[&device]));
        instance.start().unwrap();

        wait_health(&instance, "which no such device has");

        assert!(device.requests().len() < 20, "{model:?}: {}", device.requests().len());
        assert!(harness.asked::<Value>("device.state").is_empty(), "{model:?}");
        instance.stop().unwrap();
    }
}

#[test]
fn good_new_devices_wait_for_their_turn_beside_failed_logins() {
    let devices: Vec<Simulator> = (0..16)
        .map(|number| {
            simulate_with(Model::NewPlug, |options| {
                options.login = Login::Klap;
                options.port = 8080;
                options.mac = format!("5C-62-8B-01-03-{number:02}");
                if number < 2 {
                    options.password = "guessed".into();
                }
            })
        })
        .collect();
    let harness = plugin();
    let mut fields = configured(&devices.iter().collect::<Vec<_>>());
    fields["pollSeconds"] = json!("3600");
    let instance = harness.create(fields);
    instance.start().unwrap();

    for number in 2..16 {
        state(&harness, &format!("kasa-5c628b0103{number:02}"), |_| true);
    }

    let (_, message) = wait_health(&instance, "it rejected the TP-Link account");
    assert!(!message.contains("Too many logins"), "{message}");
}

#[test]
fn new_devices_that_wait_for_their_turn_hold_up_no_known_one() {
    let plug = |number: usize, password: &str| {
        simulate_with(Model::NewPlug, |options| {
            options.login = Login::Klap;
            options.port = 8080;
            options.mac = format!("5C-62-8B-01-04-{number:02}");
            options.password = password.into();
        })
    };
    let silent: Vec<Host> = (0..12).map(|_| Host::start_at(address(), 8080, |_, _| std::thread::park())).collect();
    let known: Vec<Simulator> = (0..5).map(|number| plug(number, PASSWORD)).collect();
    let wrong: Vec<Simulator> = (5..9).map(|number| plug(number, "guessed")).collect();
    let old: Vec<Simulator> = (90..96)
        .map(|number| {
            simulate_with(Model::Plug, |options| {
                options.mac = format!("5C-62-8B-01-04-{number}");
                options.answers_discovery = false;
            })
        })
        .collect();
    let stored = Stored::default();
    let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored.clone());
    let instance = harness.create(configured(&known.iter().chain(&wrong).collect::<Vec<_>>()));
    instance.start().unwrap();
    let all_up = |harness: &Harness| {
        for number in 0..5 {
            state(harness, &format!("kasa-5c628b0104{number:02}"), |_| true);
        }
    };
    all_up(&harness);
    wait_until("four failures are noted", || {
        let (_, holds) = holds_in(&stored);
        holds["failures"].as_array().unwrap().len() == 4 && holds["held"].as_object().unwrap().len() == 4
    });
    instance.stop().unwrap();

    let harness = plugin_that_remembers(Arc::new(AtomicBool::new(true)), stored);
    let mut fields = configured(&known.iter().chain(&old).collect::<Vec<_>>());
    let addresses = silent.iter().map(|host| host.address.to_string()).chain([fields["addresses"].as_str().unwrap().to_owned()]);
    fields["addresses"] = json!(addresses.collect::<Vec<_>>().join(","));
    let instance = harness.create(fields);
    instance.start().unwrap();
    all_up(&harness);
    for number in 90..96 {
        state(&harness, &format!("kasa-5c628b0104{number}"), |_| true);
    }

    let visited = silent.iter().filter(|host| host.visits() > 0).count();
    assert!(visited < 6, "{visited} of the new devices went first");
}
