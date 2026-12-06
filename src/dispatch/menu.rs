//! App and service menus: single-use inline buttons bound to the latest menu of each kind.

use super::*;

pub(super) struct Menu {
    message_id: i64,
    expires_at: Instant,
    selections: Vec<Selection>,
}

struct Selection {
    token: String,
    used: bool,
}

impl<O: HostOps> Dispatcher<O> {
    pub(super) async fn app_menu<T: Transport>(&mut self, t: &T, update_id: i64) {
        if self.config.apps.is_empty() {
            return self
                .send(
                    t,
                    "app",
                    update_id,
                    "disabled",
                    "Desktop app launching is disabled on this host.",
                )
                .await;
        }
        self.app_menu = None;
        self.app_menu = self
            .send_menu(
                t,
                update_id,
                "app",
                "Send the app you want to start",
                self.config.apps.iter().map(|app| app.label.as_str()),
            )
            .await;
    }

    pub(super) async fn send_menu<'a, T: Transport>(
        &self,
        t: &T,
        update_id: i64,
        action: &str,
        prompt: &str,
        labels: impl Iterator<Item = &'a str>,
    ) -> Option<Menu> {
        let buttons: Vec<_> = labels
            .map(|label| Button {
                text: label.to_owned(),
                callback_data: format!("{:032x}", OsRng.gen::<u128>()),
            })
            .collect();
        let (user_id, chat_id) = (self.config.allowed_user_id, self.config.allowed_chat_id);
        match t.send_menu(chat_id, prompt, &buttons).await {
            Ok(message_id) => {
                let menu = Menu {
                    message_id,
                    selections: buttons
                        .into_iter()
                        .map(|button| Selection {
                            token: button.callback_data,
                            used: false,
                        })
                        .collect(),
                    expires_at: Instant::now() + MENU_TTL,
                };
                info!(
                    action,
                    update_id,
                    user_id,
                    chat_id,
                    outcome = "prompted",
                    "handled"
                );
                Some(menu)
            }
            Err(error) => {
                warn!(action, update_id, user_id, chat_id, ?error, "menu not sent");
                None
            }
        }
    }

    pub(super) async fn menu_callback<T: Transport>(
        &mut self,
        t: &T,
        update_id: i64,
        cb: &Callback,
        now: i64,
    ) {
        let (user_id, chat_id) = (self.config.allowed_user_id, self.config.allowed_chat_id);
        let Some(message) = &cb.message else { return };
        if cb.from.is_bot
            || cb.from.id != user_id
            || message.chat.id != chat_id
            || message.chat.kind != "private"
        {
            return;
        }
        let matches = |menu: &Menu| menu.message_id == message.message_id;
        let (menu, action, kind, requesting) =
            if let Some(menu) = self.service_menu.as_mut().filter(|menu| matches(menu)) {
                (
                    Some(menu),
                    "restart_service",
                    "service",
                    "Requesting service restart…",
                )
            } else {
                (
                    self.app_menu.as_mut().filter(|menu| matches(menu)),
                    "app",
                    "app",
                    "Requesting app launch…",
                )
            };
        let selected = (|| {
            let menu = menu.ok_or_else(|| {
                "This menu is no longer active. Send /app or /restart_service.".to_owned()
            })?;
            if Instant::now() >= menu.expires_at {
                return Err(format!("This {kind} menu has expired. Send /{action}."));
            }
            if !message.fresh(now) {
                return Err(format!(
                    "This {kind} menu is no longer active. Send /{action}."
                ));
            }
            let (index, selection) = menu
                .selections
                .iter_mut()
                .enumerate()
                .find(|(_, selection)| cb.data.as_deref() == Some(selection.token.as_str()))
                .ok_or_else(|| format!("This {kind} button is invalid. Send /{action}."))?;
            if selection.used {
                return Err(format!("This {kind} button has already been used."));
            }
            selection.used = true;
            Ok(index)
        })();
        let index = match selected {
            Ok(index) => index,
            Err(text) => {
                let _ = t.answer_callback(&cb.id, &text).await;
                return;
            }
        };
        if let Err(error) = t.answer_callback(&cb.id, requesting).await {
            warn!(
                action,
                update_id,
                user_id,
                chat_id,
                ?error,
                "callback not acknowledged"
            );
        }
        if action == "restart_service" {
            return self
                .restart_unit(t, update_id, &self.config.service_units[index])
                .await;
        }
        self.launch_app(t, update_id, index).await;
    }

    async fn launch_app<T: Transport>(&self, t: &T, update_id: i64, index: usize) {
        let argv = ops::app_argv(&self.config.apps[index].desktop_id);
        let work = async {
            match self.ops.run_mutation(&argv).await {
                Ok(()) => ("requested", "App launch requested.".to_owned()),
                Err(OpError::TimedOut) => (
                    "timeout",
                    "App launch timed out; it may still have been requested.".to_owned(),
                ),
                Err(_) => ("failed", "Could not request app launch.".to_owned()),
            }
        };
        let progress = format!("Starting `{}`…", self.config.apps[index].label);
        self.reply_with_progress(t, "app", update_id, &progress, work)
            .await;
    }
}
