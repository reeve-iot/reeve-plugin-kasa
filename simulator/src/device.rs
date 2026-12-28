use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;

use crate::face::Face;
use crate::lock;
use crate::login::Klap;

pub struct Device {
    pub offers_klap: bool,
    pub face: Mutex<Face>,
    pub forbids_klap: AtomicBool,
    pub drops_after_a_command: AtomicBool,
    pub ends_sessions_after_a_command: AtomicBool,
    pub drops_proofs: AtomicBool,
    pub ends_every_session: AtomicBool,
    pub thinks_about_proofs: AtomicBool,
    pub proofs: AtomicUsize,
    pub attempts: AtomicUsize,
    pub queries: AtomicUsize,
    pub requests: Mutex<Vec<String>>,
    pub received: Mutex<Vec<(String, Vec<u8>)>>,
    pub klap: Klap,
}

impl Device {
    pub fn lock_face(&self) -> MutexGuard<'_, Face> {
        lock(&self.face)
    }

    pub fn count_query(&self) {
        self.queries.fetch_add(1, Ordering::SeqCst);
    }

    pub fn note(&self, path: &str, body: &[u8]) {
        lock(&self.received).push((path.to_owned(), body.to_vec()));
    }

    pub fn handshake1(&self, seed: &[u8]) -> Option<(String, Vec<u8>)> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let is_open = self.offers_klap && !self.forbids_klap.load(Ordering::SeqCst);
        is_open.then(|| self.klap.handshake1(seed))
    }

    pub fn drops_proofs(&self) -> bool {
        self.drops_proofs.load(Ordering::SeqCst)
    }

    pub async fn think_about(&self, path: &str, body: &[u8]) {
        if path == "/app/handshake2" || String::from_utf8_lossy(body).contains("pake_share") {
            self.proofs.fetch_add(1, Ordering::SeqCst);
            if self.thinks_about_proofs.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
        }
    }

    pub fn klap_request(&self, cookie: &str, seq: i32, body: &[u8]) -> Option<Option<Vec<u8>>> {
        if self.ends_every_session.load(Ordering::SeqCst) {
            return None;
        }
        let mut is_dropped = false;
        let mut is_command = false;
        let answer = self.klap.answer(cookie, seq, body, |request| {
            is_command = is_a_command(&request);
            let answer = self.handle(&request);
            is_dropped = answer.is_none();
            answer.unwrap_or_default()
        })?;
        if is_command && self.ends_sessions_after_a_command.load(Ordering::SeqCst) {
            self.klap.forget_sessions();
        }
        Some((!is_dropped).then_some(answer))
    }

    pub fn handle(&self, request: &Value) -> Option<Value> {
        lock(&self.requests).push(request.to_string());
        let answer = self.lock_face().answer(request);
        let is_dropped = is_a_command(request) && self.drops_after_a_command.load(Ordering::SeqCst);
        (!is_dropped).then_some(answer)
    }
}

pub fn is_a_command(request: &Value) -> bool {
    let text = request.to_string();
    ["set_device_info", "set_relay_state", "set_brightness", "light_state"].iter().any(|method| text.contains(method))
}
