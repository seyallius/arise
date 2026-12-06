//! Test fakes for the Telegram queue and host actions. Nothing here touches the network or the host.

use crate::{
    config::ServiceUnit,
    ops::{HostOps, OpError},
    telegram::{ApiError, Button, Transport, Update},
};
use std::{collections::VecDeque, sync::Mutex, time::Duration};

#[derive(Default)]
pub struct FakeTelegram {
    queue: Mutex<VecDeque<Result<Vec<Update>, ApiError>>>,
    calls: Mutex<Vec<(Option<i64>, u64)>>,
    sent: Mutex<Vec<String>>,
    pub menus: Mutex<Vec<Vec<Button>>>,
    pub answers: Mutex<Vec<String>>,
    pub fail_sends: Mutex<bool>,
    pub edits: Mutex<Vec<String>>,
    pub fail_edits: Mutex<bool>,
}

impl FakeTelegram {
    pub fn push(&self, response: Result<Vec<Update>, ApiError>) {
        self.queue.lock().unwrap().push_back(response);
    }

    pub fn calls(&self) -> Vec<(Option<i64>, u64)> {
        self.calls.lock().unwrap().clone()
    }

    pub fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }

    pub fn set_fail_sends(&self, fail: bool) {
        *self.fail_sends.lock().unwrap() = fail;
    }
}

impl Transport for FakeTelegram {
    async fn get_me(&self) -> Result<String, ApiError> {
        Ok("arise_bot".into())
    }

    async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Update>, ApiError> {
        self.calls.lock().unwrap().push((offset, timeout_secs));
        self.queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(Vec::new()))
    }

    async fn send_message(&self, _chat_id: i64, text: &str) -> Result<i64, ApiError> {
        if *self.fail_sends.lock().unwrap() {
            return Err(ApiError::Transient("transport"));
        }
        let mut sent = self.sent.lock().unwrap();
        sent.push(text.to_owned());
        Ok(sent.len() as i64)
    }

    async fn edit_message(
        &self,
        _chat_id: i64,
        message_id: i64,
        text: &str,
    ) -> Result<(), ApiError> {
        if *self.fail_edits.lock().unwrap() {
            return Err(ApiError::Transient("transport"));
        }
        self.sent.lock().unwrap()[message_id as usize - 1] = text.to_owned();
        self.edits.lock().unwrap().push(text.to_owned());
        Ok(())
    }

    async fn send_menu(
        &self,
        chat_id: i64,
        text: &str,
        buttons: &[Button],
    ) -> Result<i64, ApiError> {
        self.send_message(chat_id, text).await?;
        let mut menus = self.menus.lock().unwrap();
        menus.push(buttons.to_vec());
        Ok(menus.len() as i64)
    }

    async fn answer_callback(&self, _id: &str, text: &str) -> Result<(), ApiError> {
        self.answers.lock().unwrap().push(text.to_owned());
        Ok(())
    }
}

pub struct FakeOps {
    pub uptime: Result<Duration, OpError>,
    pub service_state: Result<String, OpError>,
    pub mutation_result: Result<(), OpError>,
    pub mutation_delay: Duration,
    pub mutations: Mutex<Vec<Vec<String>>>,
}

impl Default for FakeOps {
    fn default() -> Self {
        Self {
            uptime: Ok(Duration::from_secs(3_600)),
            service_state: Ok("active (running)".into()),
            mutation_result: Ok(()),
            mutation_delay: Duration::ZERO,
            mutations: Mutex::default(),
        }
    }
}

impl FakeOps {
    pub fn mutations(&self) -> Vec<Vec<String>> {
        self.mutations.lock().unwrap().clone()
    }
}

impl HostOps for FakeOps {
    async fn os_uptime(&self) -> Result<Duration, OpError> {
        self.uptime
    }

    async fn service_state(&self, _unit: &ServiceUnit) -> Result<String, OpError> {
        self.service_state.clone()
    }

    async fn run_mutation(&self, argv: &[String]) -> Result<(), OpError> {
        self.mutations.lock().unwrap().push(argv.to_vec());
        if !self.mutation_delay.is_zero() {
            tokio::time::sleep(self.mutation_delay).await;
        }
        self.mutation_result
    }
}
