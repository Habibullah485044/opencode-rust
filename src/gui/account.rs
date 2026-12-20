//! The login page (Habi Code private key) and the ads from the admin page.

use super::*;

/// How often the ads are asked for again.
const ADS_EVERY: Duration = Duration::from_secs(10 * 60);
/// New (B-ads-retry): after a failed fetch, ask again soon instead of after ADS_EVERY.
/// Seen live in core.log on 2026-11-21 18:46: one DNS failure at start left the window
/// with no model picker and no ads for the whole 2-minute session, because the next try
/// was 10 minutes away.
const RETRY_AFTER_SECS: [u64; 4] = [5, 15, 30, 60];

/// How long to wait before the next fetch: ADS_EVERY when both the models and the ads
/// arrived, otherwise 5 s, 15 s, 30 s and then every 60 s until they do.
fn next_fetch_wait(all_ok: bool, failures_in_a_row: usize) -> Duration {
    if all_ok {
        return ADS_EVERY;
    }
    let i = failures_in_a_row.saturating_sub(1).min(RETRY_AFTER_SECS.len() - 1);
    Duration::from_secs(RETRY_AFTER_SECS[i])
}
/// What the window starts with: signed in or not, cached live models (for
/// instant display names before the background fetch finishes), and URL repair
/// for saved free OpenCode models.
pub(super) fn init_account(gs: &mut GuiState) {
    gs.account = crate::habi_site::load_account();
    gs.login.needed = crate::habi_site::login_needed(&gs.account);
    let cached = crate::habi_site::load_cached_models();
    if !cached.is_empty() {
        gs.set_habi_models(cached);
    }
    let is_free = crate::provider::is_free_opencode_model(&gs.settings.model)
        || crate::habi_site::pickable(&gs.habi_models, &gs.settings.model)
            .is_some_and(|m| m.in_rs == 0.0 && m.out_rs == 0.0);
    if is_free && !crate::provider::is_opencode_provider(&gs.settings.base_url) {
        gs.settings.base_url = crate::provider::OPENCODE_INFERENCE.to_string();
        gs.pending_model_sync = Some(gs.settings.model.clone());
    }
}

impl App {
    /// Login page → Sign in: ask the website off the event loop.
    pub(super) fn on_account_login(&mut self, code: String) -> bool {
        if self.gs.login.busy {
            return false;
        }
        self.gs.login.busy = true;
        self.gs.login.error = None;
        let (tx, proxy) = (self.done_tx.clone(), self.proxy.clone());
        self.rt.spawn(async move {
            let result = crate::habi_site::login(&code).await;
            drop(code);
            let done: Done = Box::new(move |gs, _| {
                gs.login.busy = false;
                match result {
                    Ok(l) => gs.pending_login = Some(l),
                    Err(e) => gs.login.error = Some(e),
                }
                true
            });
            let _ = tx.send(done);
            let _ = proxy.send_event(AppEvent::Wake);
        });
        true
    }

    /// A sign-in that worked: remember the account, and save the website's
    /// key and address as the provider (the same path as Settings → Save).
    pub(super) fn apply_login(&mut self, l: crate::habi_site::Login) -> bool {
        let account = crate::habi_site::AccountFile { account: Some(l.account.clone()), own_api: false };
        if let Err(e) = crate::habi_site::save_account(&account) {
            self.gs.login.error = Some(format!("Signed in, but this PC could not remember it: {e:#}"));
            return true;
        }
        self.gs.account = account;
        self.gs.login = LoginUi::default();
        // Keep a Habi Code model already chosen; anything else starts on
        // the default model.
        let model = if crate::config::is_habi_gateway(&self.gs.settings.base_url)
            && !self.gs.settings.model.trim().is_empty()
            && crate::habi_site::pickable(&self.gs.habi_models, &self.gs.settings.model).is_some()
        {
            self.gs.settings.model.clone()
        } else {
            self.gs.habi_models.first().map(|m| m.id.clone()).unwrap_or_default()
        };
        let effort = self.gs.settings.reasoning_effort.clone();
        let balance = l.balance_rs.map(|b| format!(" Balance: Rs {b:.2}.")).unwrap_or_default();
        self.gs.push(EntryKind::System, format!("Signed in to HABI CODE as {}.{balance}", l.account));
        self.on_save_settings(l.base_url, model, Some(l.key), effort)
    }

    /// Login page → "Use my own API key instead": no login page again;
    /// the page opens Settings.
    pub(super) fn on_account_own_api(&mut self) -> bool {
        self.gs.account.own_api = true;
        if let Err(e) = crate::habi_site::save_account(&self.gs.account) {
            gui_log(&format!("[gui] could not save the account file: {e:#}"));
        }
        self.gs.login = LoginUi::default();
        true
    }

    /// Settings → Sign out: forget the account and show the login page.
    pub(super) fn on_account_logout(&mut self) -> bool {
        if crate::tester::locked().is_some() {
            self.gs.push(EntryKind::System, crate::tester::locked_note());
            return true;
        }
        self.gs.account = crate::habi_site::AccountFile::default();
        if let Err(e) = crate::habi_site::save_account(&self.gs.account) {
            gui_log(&format!("[gui] could not save the account file: {e:#}"));
        }
        self.gs.login = LoginUi { needed: true, busy: false, error: None };
        true
    }

    /// Fetch the picker's models and the ads now and every few minutes, for
    /// as long as the app runs.
    pub(super) fn start_ads(&self) {
        let (tx, proxy) = (self.done_tx.clone(), self.proxy.clone());
        self.rt.spawn(async move {
            let mut failures = 0usize;
            loop {
                let mut all_ok = true;
                // Offline or an older website: the list stays as it was (an
                // empty list leaves the picker showing only the model in use).
                match crate::habi_site::fetch_models().await {
                    Ok(models) => {
                        crate::habi_site::save_cached_models(&models);
                        let done: Done = Box::new(move |gs, _| {
                            let changed = gs.set_habi_models(models);
                            if let Some(m) = crate::habi_site::pickable(&gs.habi_models, &gs.settings.model) {
                                if m.in_rs == 0.0 && m.out_rs == 0.0 && !crate::provider::is_opencode_provider(&gs.settings.base_url) {
                                    gs.settings.base_url = crate::provider::OPENCODE_INFERENCE.to_string();
                                    gs.pending_model_sync = Some(m.id.clone());
                                }
                            }
                            changed
                        });
                        if tx.send(done).is_err() {
                            return;
                        }
                        let _ = proxy.send_event(AppEvent::Wake);
                    }
                    Err(e) => {
                        all_ok = false;
                        gui_log(&format!("[gui] models: {e:#}"));
                    }
                }
                match crate::habi_site::fetch_ads().await {
                    Ok(ads) => {
                        let done: Done = Box::new(move |gs, _| {
                            if gs.ads == ads {
                                return false;
                            }
                            gs.ads = ads;
                            gs.queue_ads();
                            false
                        });
                        if tx.send(done).is_err() {
                            return;
                        }
                        let _ = proxy.send_event(AppEvent::Wake);
                    }
                    Err(e) => {
                        all_ok = false;
                        gui_log(&format!("[gui] ads: {e:#}"));
                    }
                }
                failures = if all_ok { 0 } else { failures + 1 };
                let wait = next_fetch_wait(all_ok, failures);
                if !all_ok {
                    gui_log(&format!("[gui] models/ads: trying the website again in {} s", wait.as_secs()));
                }
                tokio::time::sleep(wait).await;
            }
        });
    }

    /// The composer's model picker: switch to a model the website listed,
    /// on the same provider address and effort (the Settings → Save path).
    pub(super) fn on_pick_model(&mut self, id: String) -> bool {
        let Some(model) = self.gs.picked_model(&id) else {
            if crate::habi_site::pickable(&self.gs.habi_models, &id).is_none() {
                gui_log("[gui] pick_model: not a listed model, ignored");
            }
            return false;
        };
        let is_free = crate::habi_site::pickable(&self.gs.habi_models, &model)
            .map(|m| m.in_rs == 0.0 && m.out_rs == 0.0)
            .unwrap_or(false);
        let base_url = if is_free {
            crate::provider::OPENCODE_INFERENCE.to_string()
        } else {
            self.gs.settings.base_url.clone()
        };
        let api_key = if is_free { Some("public".to_string()) } else { None };
        let effort = self.gs.settings.reasoning_effort.clone();
        self.on_save_settings(base_url, model, api_key, effort)
    }

    /// An ad came on screen: count it (once per ad per run, the page decides).
    pub(super) fn on_ad_view(&self, id: i64) -> bool {
        if self.gs.ads.iter().any(|a| a.id == id) {
            self.rt.spawn(crate::habi_site::ad_event(id, "view"));
        }
        false
    }

    /// An ad was clicked: open ITS link (from the website, never from the
    /// page) in the browser, and count the click.
    pub(super) fn on_ad_click(&mut self, id: i64) -> bool {
        let Some(ad) = self.gs.ads.iter().find(|a| a.id == id) else { return false };
        if let Err(e) = crate::habi_site::open_link(&ad.link) {
            gui_log(&format!("[gui] ad link: {e:#}"));
            return false;
        }
        self.rt.spawn(crate::habi_site::ad_event(id, "click"));
        false
    }

    pub(super) fn on_open_signup(&self) -> bool {
        if let Err(e) = crate::habi_site::open_link(crate::habi_site::SIGNUP_URL) {
            gui_log(&format!("[gui] signup link: {e:#}"));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B-ads-retry: a failed fetch is retried within seconds, not after 10 minutes.
    /// Seen live: a DNS failure at start left no model picker and no ads all session.
    #[test]
    fn a_failed_fetch_is_retried_soon_and_a_good_one_waits_the_full_interval() {
        assert_eq!(next_fetch_wait(true, 0), ADS_EVERY);
        assert_eq!(next_fetch_wait(false, 1), Duration::from_secs(5));
        assert_eq!(next_fetch_wait(false, 2), Duration::from_secs(15));
        assert_eq!(next_fetch_wait(false, 3), Duration::from_secs(30));
        assert_eq!(next_fetch_wait(false, 4), Duration::from_secs(60));
        // It keeps trying every minute while the website stays unreachable.
        assert_eq!(next_fetch_wait(false, 50), Duration::from_secs(60));
        // Never as slow as the normal refresh while something is missing.
        for n in 1..10 {
            assert!(next_fetch_wait(false, n) < ADS_EVERY);
        }
    }
}
