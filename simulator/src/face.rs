use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};

const UNKNOWN_METHOD: i64 = -1002;
const REFUSED: i64 = -1008;
const PAGE: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Plug,
    MeteredPlug,
    WallSwitch,
    Dimmer,
    PowerStrip,
    WhiteBulb,
    Bulb,
    LightStrip,
    NewPlug,
    NewMeteredPlug,
    NewWallSwitch,
    NewDimmer,
    NewPowerStrip,
    Hub,
    TapoPlug,
}

impl Model {
    pub const ALL: [Model; 15] = [
        Model::Plug,
        Model::MeteredPlug,
        Model::WallSwitch,
        Model::Dimmer,
        Model::PowerStrip,
        Model::WhiteBulb,
        Model::Bulb,
        Model::LightStrip,
        Model::NewPlug,
        Model::NewMeteredPlug,
        Model::NewWallSwitch,
        Model::NewDimmer,
        Model::NewPowerStrip,
        Model::Hub,
        Model::TapoPlug,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Model::Plug => "HS103",
            Model::MeteredPlug => "HS110",
            Model::WallSwitch => "HS200",
            Model::Dimmer => "HS220",
            Model::PowerStrip => "HS300",
            Model::WhiteBulb => "KL110",
            Model::Bulb => "KL130",
            Model::LightStrip => "KL430",
            Model::NewPlug => "EP10",
            Model::NewMeteredPlug => "KP125M",
            Model::NewWallSwitch => "KS205",
            Model::NewDimmer => "KS225",
            Model::NewPowerStrip => "EP40M",
            Model::Hub => "KH100",
            Model::TapoPlug => "P100",
        }
    }

    pub fn family(self) -> &'static str {
        match self {
            Model::Plug | Model::MeteredPlug | Model::WallSwitch | Model::Dimmer | Model::PowerStrip => "IOT.SMARTPLUGSWITCH",
            Model::WhiteBulb | Model::Bulb | Model::LightStrip => "IOT.SMARTBULB",
            Model::NewPlug | Model::NewMeteredPlug | Model::NewPowerStrip => "SMART.KASAPLUG",
            Model::NewWallSwitch | Model::NewDimmer => "SMART.KASASWITCH",
            Model::Hub => "SMART.KASAHUB",
            Model::TapoPlug => "SMART.TAPOPLUG",
        }
    }

    pub fn is_old(self) -> bool {
        self.family().starts_with("IOT.")
    }

    fn components(self) -> &'static [&'static str] {
        match self {
            Model::NewMeteredPlug => &["device", "energy_monitoring"],
            Model::NewDimmer => &["device", "brightness"],
            Model::NewPowerStrip | Model::Hub => &["device", "control_child", "child_device"],
            _ => &["device"],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Obedience {
    #[default]
    Obeys,
    Refuses,
    Ignores,
}

pub struct Face {
    model: Model,
    pub info: Value,
    pub children: Vec<Value>,
    pub meter: Value,
    pub usage: Value,
    pub logs: Vec<Value>,
    pub refuses_logs_of: Option<Value>,
    pub empty_looks_at_logs: u32,
    pub obedience: Obedience,
    pub obeys_only: Option<usize>,
}

impl Face {
    pub fn new(model: Model, mac: &str, nickname: &str) -> Face {
        let info = if model.is_old() { old_info(model, mac, nickname) } else { new_info(model, mac, nickname) };
        Face {
            model,
            info,
            children: children(model),
            meter: json!({"current_ma": 435, "energy_wh": 1200, "power_mw": 98_500, "voltage_mv": 230_400, "total_wh": 7300}),
            usage: json!({"current_power": 98_400, "today_energy": 512, "month_energy": 9100}),
            logs: Vec::new(),
            refuses_logs_of: None,
            empty_looks_at_logs: 0,
            obedience: Obedience::default(),
            obeys_only: None,
        }
    }

    pub fn child(&mut self, name: &str) -> &mut Value {
        let nickname = STANDARD.encode(name);
        let found = self.children.iter_mut().find(|child| child["nickname"] == nickname.as_str());
        found.unwrap_or_else(|| panic!("no child is named {name}"))
    }

    pub fn answer(&mut self, request: &Value) -> Value {
        if self.model.is_old() {
            return self.answer_old(request);
        }
        let outcome = match request["method"].as_str() {
            Some("control_child") => self.control_child(&request["params"]),
            Some(method) => self.own(method, &request["params"]),
            None => Err(REFUSED),
        };
        reply(outcome)
    }

    fn own(&mut self, method: &str, params: &Value) -> Result<Value, i64> {
        match method {
            "component_nego" => {
                let components: Vec<Value> = self.model.components().iter().map(|id| json!({"id": id, "ver_code": 1})).collect();
                Ok(json!({"component_list": components}))
            }
            "get_device_info" => Ok(self.info.clone()),
            "set_device_info" => {
                let obedience = self.next_obedience();
                set(&mut self.info, params, obedience)
            }
            "get_emeter_data" if self.model == Model::NewMeteredPlug => Ok(self.meter.clone()),
            "get_energy_usage" if self.model == Model::NewMeteredPlug => Ok(self.usage.clone()),
            "get_child_device_list" if self.model.components().contains(&"child_device") => {
                let start = params["start_index"].as_u64().unwrap_or(0) as usize;
                let page: Vec<Value> = self.children.iter().skip(start).take(PAGE).cloned().collect();
                Ok(json!({"child_device_list": page, "start_index": start, "sum": self.children.len()}))
            }
            _ => Err(UNKNOWN_METHOD),
        }
    }

    fn answer_old(&mut self, request: &Value) -> Value {
        let ids = request["context"]["child_ids"].as_array().cloned().unwrap_or_default();
        let mut answer = json!({});
        for (service, methods) in request.as_object().into_iter().flatten().filter(|(service, _)| *service != "context") {
            for (method, arguments) in methods.as_object().into_iter().flatten() {
                answer[service][method] = self.of_old(service, method, arguments, &ids);
            }
        }
        answer
    }

    fn of_old(&mut self, service: &str, method: &str, arguments: &Value, ids: &[Value]) -> Value {
        let is_light = matches!(self.model, Model::WhiteBulb | Model::Bulb | Model::LightStrip);
        match (service, method) {
            ("system", "get_sysinfo") => self.info.clone(),
            ("emeter", "get_realtime") if matches!(self.model, Model::MeteredPlug | Model::PowerStrip) => self.meter.clone(),
            ("system", "set_relay_state") if !is_light => self.write(|info| {
                let state = arguments["state"].clone();
                match info["children"].as_array_mut() {
                    Some(sockets) => {
                        sockets
                            .iter_mut()
                            .filter(|socket| ids.contains(&socket["id"]))
                            .for_each(|socket| socket["state"] = state.clone());
                    }
                    None => info["relay_state"] = state,
                }
            }),
            ("smartlife.iot.dimmer", "set_brightness") if self.model == Model::Dimmer => {
                self.write(|info| info["brightness"] = arguments["brightness"].clone())
            }
            ("smartlife.iot.smartbulb.lightingservice", "transition_light_state")
                if is_light && self.model != Model::LightStrip =>
            {
                self.write(|info| shine(info, arguments))
            }
            ("smartlife.iot.lightStrip", "set_light_state") if self.model == Model::LightStrip => {
                self.write(|info| shine(info, arguments))
            }
            _ => json!({"err_code": -2, "err_msg": "member not support"}),
        }
    }

    fn write(&mut self, apply: impl FnOnce(&mut Value)) -> Value {
        match self.next_obedience() {
            Obedience::Obeys => apply(&mut self.info),
            Obedience::Ignores => {}
            Obedience::Refuses => return json!({"err_code": -3, "err_msg": "invalid argument"}),
        }
        json!({"err_code": 0})
    }

    fn next_obedience(&mut self) -> Obedience {
        match &mut self.obeys_only {
            Some(0) => Obedience::Refuses,
            Some(left) => {
                *left -= 1;
                self.obedience
            }
            None => self.obedience,
        }
    }

    fn control_child(&mut self, params: &Value) -> Result<Value, i64> {
        let index = self.children.iter().position(|child| child["device_id"] == params["device_id"]).ok_or(REFUSED)?;
        let requests = params["requestData"]["params"]["requests"].as_array().ok_or(REFUSED)?;
        let mut responses = Vec::new();
        for request in requests {
            let method = request["method"].as_str().ok_or(REFUSED)?;
            let mut response = reply(self.of_child(index, method, &request["params"]));
            response["method"] = json!(method);
            responses.push(response);
        }
        Ok(json!({"responseData": {"result": {"responses": responses}}}))
    }

    fn of_child(&mut self, index: usize, method: &str, params: &Value) -> Result<Value, i64> {
        match method {
            "get_device_info" => Ok(self.children[index].clone()),
            "set_device_info" => {
                let obedience = self.next_obedience();
                set(&mut self.children[index], params, obedience)
            }
            "get_trigger_logs" if self.refuses_logs_of.as_ref() != Some(&self.children[index]["device_id"]) => {
                let size = params["page_size"].as_u64().unwrap_or(0) as usize;
                let start = params["start_id"].as_u64().filter(|start| *start > 0).unwrap_or(u64::MAX);
                let is_wanted = |log: &&Value| log["id"].as_u64().is_some_and(|id| id <= start);
                let size = if self.empty_looks_at_logs > 0 { 0 } else { size };
                self.empty_looks_at_logs = self.empty_looks_at_logs.saturating_sub(1);
                let logs: Vec<Value> = self.logs.iter().rev().filter(is_wanted).take(size).cloned().collect();
                let newest = logs.first().map_or(json!(0), |log| log["id"].clone());
                Ok(json!({"start_id": newest, "sum": self.logs.len(), "logs": logs}))
            }
            _ => Err(UNKNOWN_METHOD),
        }
    }
}

fn shine(info: &mut Value, arguments: &Value) {
    let was_on = info["light_state"]["on_off"] == 1;
    let mut shade = if was_on { info["light_state"].clone() } else { info["light_state"]["dft_on_state"].clone() };
    let is_on = arguments["on_off"] == 1;
    for part in ["hue", "saturation", "color_temp", "brightness"] {
        if !arguments[part].is_null() {
            shade[part] = arguments[part].clone();
        }
    }
    info["light_state"] = if is_on {
        shade["on_off"] = json!(1);
        shade
    } else {
        json!({"on_off": 0, "dft_on_state": shade})
    };
}

fn old_info(model: Model, mac: &str, nickname: &str) -> Value {
    let mut info = json!({
        "sw_ver": "1.0.6 Build 180627 Rel.081000",
        "hw_ver": "1.0",
        "model": format!("{}(US)", model.name()),
        "deviceId": "8006000000000000000000000000000000000000",
        "rssi": -58,
        "alias": nickname,
        "err_code": 0,
    });
    if matches!(model, Model::WhiteBulb | Model::Bulb | Model::LightStrip) {
        let has_colours = i32::from(model != Model::WhiteBulb);
        merge(
            &mut info,
            &json!({
                "mic_type": model.family(), "mic_mac": mac.replace('-', ""), "is_dimmable": 1, "is_color": has_colours,
                "is_variable_color_temp": has_colours, "light_state": {
                    "on_off": 0, "dft_on_state": {"mode": "normal", "hue": 0, "saturation": 0, "color_temp": 2700, "brightness": 50},
                },
            }),
        );
        if model == Model::LightStrip {
            merge(&mut info, &json!({"length": 16, "lighting_effect_state": {"enable": 0, "name": ""}}));
        }
        return info;
    }
    merge(
        &mut info,
        &json!({
            "type": model.family(), "mac": mac.replace('-', ":"), "led_off": 0, "dev_name": match model {
                Model::WallSwitch => "Smart Wi-Fi Light Switch",
                Model::Dimmer => "Smart Wi-Fi Dimmer",
                Model::PowerStrip => "Smart Wi-Fi Power Strip",
                _ => "Smart Wi-Fi Plug",
            },
            "feature": if matches!(model, Model::MeteredPlug | Model::PowerStrip) { "TIM:ENE" } else { "TIM" },
        }),
    );
    if model == Model::PowerStrip {
        let sockets: Vec<Value> = (0..6)
            .map(|index| {
                json!({
                    "id": format!("8006000000000000000000000000000000000000{index:02}"), "state": 0,
                    "alias": format!("Outlet {}", index + 1), "on_time": 0,
                })
            })
            .collect();
        merge(&mut info, &json!({"child_num": 6, "children": sockets}));
    } else {
        info["relay_state"] = json!(0);
    }
    if model == Model::Dimmer {
        info["brightness"] = json!(50);
    }
    info
}

fn new_info(model: Model, mac: &str, nickname: &str) -> Value {
    let mut info = json!({
        "device_id": format!("80{}", mac.replace('-', "")),
        "fw_ver": "1.4.8 Build 260601 Rel.120000",
        "hw_ver": "1.0",
        "mac": mac,
        "model": model.name(),
        "nickname": STANDARD.encode(nickname),
        "type": model.family(),
    });
    if !matches!(model, Model::NewPowerStrip | Model::Hub) {
        info["device_on"] = json!(false);
    }
    if model.components().contains(&"brightness") {
        info["brightness"] = json!(50);
    }
    info
}

fn reply(outcome: Result<Value, i64>) -> Value {
    match outcome {
        Ok(Value::Null) => json!({"error_code": 0}),
        Ok(result) => json!({"error_code": 0, "result": result}),
        Err(code) => json!({"error_code": code}),
    }
}

fn set(target: &mut Value, params: &Value, obedience: Obedience) -> Result<Value, i64> {
    match obedience {
        Obedience::Obeys => merge(target, params),
        Obedience::Ignores => {}
        Obedience::Refuses => return Err(REFUSED),
    }
    Ok(Value::Null)
}

fn merge(target: &mut Value, source: &Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) {
        target.extend(source.iter().map(|(key, value)| (key.clone(), value.clone())));
    }
}

fn children(model: Model) -> Vec<Value> {
    match model {
        Model::NewPowerStrip => (1..=2).map(socket).collect(),
        Model::Hub => vec![
            sensor("01", "T100", "Hall motion", json!({"detected": false})),
            sensor("02", "T110", "Front door", json!({"open": false})),
            sensor("03", "T300", "Washing machine", json!({"in_alarm": false, "water_leak_status": "normal"})),
            sensor(
                "04",
                "T315",
                "Cellar",
                json!({
                    "current_temp": 18.4, "current_temp_exception": 0.0, "current_humidity": 61, "current_humidity_exception": 0,
                    "temp_unit": "celsius", "battery_percentage": 80,
                }),
            ),
            sensor(
                "05",
                "KE100",
                "Radiator",
                json!({
                    "child_protection": false, "current_temp": 20.5, "frost_protection_on": false, "location": "",
                    "max_control_temp": 30, "min_control_temp": 5, "target_temp": 21.0, "temp_offset": 0,
                    "temp_unit": "celsius", "trv_states": ["heating"],
                }),
            ),
            sensor("06", "S200B", "Bedside button", json!({})),
            sensor("07", "S210", "Ceiling light", json!({"device_on": false})),
        ],
        _ => Vec::new(),
    }
}

fn socket(position: usize) -> Value {
    json!({
        "device_id": format!("8000000000000000000000000000000000000304{position:02}"),
        "device_on": false,
        "model": "EP40M",
        "nickname": STANDARD.encode(format!("Socket {position}")),
        "position": position,
        "slot_number": 4,
        "type": "SMART.KASAPLUG",
    })
}

fn sensor(id: &str, model: &str, name: &str, own: Value) -> Value {
    let mut common: Map<String, Value> = [
        ("at_low_battery", json!(false)),
        ("avatar", json!("")),
        ("bind_count", json!(1)),
        ("category", json!("subg.trigger")),
        ("device_id", json!(format!("802E0000000000000000000000000000000000{id}"))),
        ("fw_ver", json!("1.12.0 Build 230512 Rel.103040")),
        ("hw_id", json!("0123456789ABCDEF0123456789ABCDEF")),
        ("hw_ver", json!("1.0")),
        ("jamming_rssi", json!(-113)),
        ("jamming_signal_level", json!(1)),
        ("lastOnboardingTimestamp", json!(1_700_000_000)),
        ("mac", json!(format!("F0A7310000{id}"))),
        ("model", json!(model)),
        ("nickname", json!(STANDARD.encode(name))),
        ("oem_id", json!("FEDCBA9876543210FEDCBA9876543210")),
        ("parent_device_id", json!("8000000000000000000000000000000000000100")),
        ("region", json!("Europe/London")),
        ("report_interval", json!(16)),
        ("rssi", json!(-45)),
        ("signal_level", json!(3)),
        ("specs", json!("EU")),
        ("status", json!("online")),
        ("status_follow_edge", json!(false)),
        ("type", json!("SMART.TAPOSENSOR")),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();
    common.extend(own.as_object().cloned().unwrap_or_default());
    Value::Object(common)
}
