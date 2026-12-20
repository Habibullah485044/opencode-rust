//! The Settings page (provider, system prompt, temperature, model list) and
//! the composer's autonomy selector.

use super::*;

/// Save the Settings page and build the client it describes. Returns the
/// config path, the new client and whether a key is set.
pub(super) fn save_settings(
    st: &server::AppState,
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
    effort: &str,
) -> Result<(std::path::PathBuf, crate::provider::Client, bool)> {
    if base_url.trim().is_empty() || model.trim().is_empty() {
        anyhow::bail!("the provider address and the model are both needed");
    }
    let path = crate::settings::save_provider(base_url, model, effort)?;
    let typed = api_key.map(str::trim).filter(|k| !k.is_empty());
    if let Some(k) = typed {
        crate::settings::save_api_key(k, base_url)?;
    }
    let mut p = st.cfg.provider.clone();
    p.base_url = base_url.trim().to_string();
    p.model = model.trim().to_string();
    p.reasoning_effort = (!effort.trim().is_empty()).then(|| effort.trim().to_string());
    // Same precedence as `Config::load` (environment > typed/file > saved),
    // and the old key does not follow a changed address to another host.
    let origin = crate::config::key_origin(base_url);
    let mut candidates: Vec<(String, String)> = typed.map(|k| (k.to_string(), origin.clone())).into_iter().collect();
    if let Some(o) = &st.cfg.provider.api_key_origin {
        candidates.push((st.cfg.provider.api_key.clone(), o.clone()));
    }
    for (k, o) in crate::settings::load_api_keys() {
        candidates.push((k, o.unwrap_or_else(|| crate::config::key_origin(&st.cfg.provider.base_url))));
    }
    let env_key = std::env::var("OPENCODE_RUST_API_KEY").ok();
    let (key, key_origin, withheld) = crate::config::choose_api_key(base_url, env_key.as_deref(), &candidates);
    p.api_key = key;
    p.api_key_origin = key_origin;
    p.key_withheld_for = withheld;
    let client = crate::provider::Client::from_cfg(p.base_url.trim_end_matches('/'), &p)?;
    Ok((path, client, !p.api_key.is_empty()))
}

/// The line Save shows when the provider has no key of its own: a key saved
/// for another provider is never sent here, and the page used to look saved.
pub(super) fn no_key_line(base_url: &str, withheld: Option<&str>) -> String {
    let here = crate::config::key_origin(base_url);
    match withheld {
        Some(other) => format!(
            "No API key is saved for {here}. The saved key belongs to {other}, so it is not sent here. \
             Paste this provider's key in Settings and Save."
        ),
        None => format!("No API key is saved for {here}. Paste its key in Settings and Save, unless it needs none."),
    }
}

/// T-052: what to show under Load models when no list came back (`None` =
/// models arrived). The provider's own error text is kept (a 401 says so).
pub(super) fn models_error(listed: &Result<Vec<String>>, base_url: &str) -> Option<String> {
    match listed {
        Ok(ids) if !ids.is_empty() => None,
        Ok(_) => Some(format!(
            "{base_url}/models listed no models. Check the saved address and key (Save first), then try again."
        )),
        Err(e) => Some(format!("Could not load models: {e:#}")),
    }
}

impl App {
    /// Settings page: save the provider and switch the live client to it.
    pub(super) fn on_save_settings(
        &mut self,
        base_url: String,
        model: String,
        api_key: Option<String>,
        effort: String,
    ) -> bool {
        // The test version's connection is fixed (crate::tester).
        if crate::tester::locked().is_some() {
            let _ = (base_url, model, api_key, effort);
            self.gs.push(EntryKind::System, crate::tester::locked_note());
            return true;
        }
        // Fix the usual address mistakes first (no https://, a pasted
        // `/chat/completions`, OpenRouter without /api), and say so.
        let fixed = crate::conncheck::normalize_base_url(&base_url);
        if let Some(note) = &fixed.note {
            self.gs.push(EntryKind::System, note.clone());
        }
        let base_url = fixed.url;
        // On Habi Code, a provider's own model id becomes the Habi name.
        let model =
            match crate::config::is_habi_gateway(&base_url).then(|| crate::config::habi_model_name(&model)).flatten() {
                Some(habi) => {
                    self.gs.push(
                        EntryKind::System,
                        format!("HABI CODE calls this model `{habi}` (not `{}`): saved as `{habi}`.", model.trim()),
                    );
                    habi
                }
                None => model,
            };
        let text = match save_settings(&self.st, &base_url, &model, api_key.as_deref(), &effort) {
            Ok((path, client, has_key)) => {
                let is_free_oc = crate::provider::is_opencode_provider(&base_url)
                    || crate::provider::is_free_opencode_model(&model);
                if !has_key && !is_free_oc {
                    let withheld = client.key_withheld_for().map(str::to_string);
                    self.gs.push(EntryKind::Error, no_key_line(&base_url, withheld.as_deref()));
                }
                let (st2, tx, proxy) = (self.st.clone(), self.done_tx.clone(), self.proxy.clone());
                let (key, api, wanted) = if is_free_oc {
                    ("public".to_string(), client.api(), model.clone())
                } else {
                    (client.api_key().to_string(), client.api(), model.clone())
                };
                let checked = if is_free_oc {
                    crate::provider::OPENCODE_INFERENCE.to_string()
                } else {
                    base_url.trim_end_matches('/').to_string()
                };
                self.rt.spawn(async move {
                    // The status check, the context window and the
                    // system-message probe all move to the new provider.
                    st2.switch_client(client).await;
                    // Then one real question, so Save says "connected" or
                    // exactly what is wrong, instead of only "saved".
                    let report = crate::conncheck::check(&checked, api, &key, &wanted).await;
                    gui_log(&format!("[gui] settings check: {}", report.line));
                    let done: Done = Box::new(move |gs, _| {
                        let kind = if report.ok { EntryKind::System } else { EntryKind::Error };
                        gs.push(kind, report.line);
                        true
                    });
                    let _ = tx.send(done);
                    let _ = proxy.send_event(AppEvent::Wake);
                });
                self.gs.settings.base_url = base_url;
                self.gs.settings.model = model;
                self.gs.settings.reasoning_effort = effort;
                self.gs.settings.has_key = has_key;
                self.gs.settings.needs_setup = false;
                format!(
                    "Settings saved to {}. The new model is used from the next message; \
                     a few options (small model, limits) apply after a restart. Checking the connection…",
                    path.display()
                )
            }
            Err(e) => format!("Settings not saved: {e:#}"),
        };
        self.gs.push(EntryKind::System, text);
        true
    }

    /// Settings → System prompt.
    pub(super) fn on_save_prompt(&mut self, text: String, replace: bool) -> bool {
        let note = match self.st.set_user_prompt(&text, replace) {
            Ok(_) => {
                self.gs.settings.system_prompt = text.trim().to_string();
                self.gs.settings.prompt_replaces = replace;
                match (text.trim().is_empty(), replace) {
                    (true, _) => "System prompt cleared: Habi's own instructions are used.".to_string(),
                    (false, true) => "Your system prompt is now the only one, with the tool guide after it; Habi's own extra steps (spec, final check, design review, ponytail review) are off. It applies from the next message.".to_string(),
                    (false, false) => "Your instructions are added after Habi's. They apply from the next message.".to_string(),
                }
            }
            Err(e) => format!("System prompt not saved: {e:#}"),
        };
        self.gs.push(EntryKind::System, note);
        true
    }

    /// Settings → Temperature.
    pub(super) fn on_save_temperature(&mut self, t: Option<f32>) -> bool {
        // The customer build sets no temperature (crate::habi_site::provider_locked).
        if crate::habi_site::provider_locked() {
            self.gs.push(EntryKind::System, "This version of HABI CODE sets the temperature itself.".to_string());
            return true;
        }
        let note = match crate::settings::save_temperature(t) {
            Ok(_) => {
                let st2 = self.st.clone();
                self.rt.spawn(async move {
                    st2.client.lock().await.set_temperature(t);
                });
                self.gs.settings.temperature = t;
                match t {
                    None => "Temperature: the model's default (none sent).".to_string(),
                    Some(t) => format!("Temperature set to {t:.1}. It applies from the next message."),
                }
            }
            Err(e) => format!("Temperature not saved: {e:#}"),
        };
        self.gs.push(EntryKind::System, note);
        true
    }

    /// Settings page: ask the provider which models it has (the answer comes
    /// back as a `ModelInfo` event). T-052: when none come back, say why
    /// under Load models instead of a generic text after a timeout.
    pub(super) fn on_list_models(&self, typed_url: Option<String>, typed_key: Option<String>) {
        let (st2, tx, proxy) = (self.st.clone(), self.done_tx.clone(), self.proxy.clone());
        // The address typed in the box (saved or not), else the saved one.
        let base_url = match typed_url.as_deref() {
            Some(u) => crate::conncheck::normalize_base_url(u).url,
            None => self.gs.settings.base_url.clone(),
        }
        .trim_end_matches('/')
        .to_string();
        // A typed key goes only to the typed address; otherwise a saved key
        // is used only for the address it was saved for.
        let key = typed_key.unwrap_or_else(|| {
            let mut candidates = Vec::new();
            if let Some(o) = &self.st.cfg.provider.api_key_origin {
                candidates.push((self.st.cfg.provider.api_key.clone(), o.clone()));
            }
            for (k, o) in crate::settings::load_api_keys() {
                candidates.push((k, o.unwrap_or_default()));
            }
            crate::config::choose_api_key(&base_url, None, &candidates).0
        });
        self.rt.spawn(async move {
            let saved = st2.client.lock().await.clone();
            let same = saved.base_url().trim_end_matches('/') == base_url && key == saved.api_key();
            let client = if same {
                saved
            } else {
                match crate::provider::Client::new(&base_url, &key, &saved.model, 30) {
                    Ok(c) => c,
                    Err(_) => saved,
                }
            };
            let listed = client.list_models().await;
            if let Some(why) = models_error(&listed, &base_url) {
                let done: Done = Box::new(move |gs, _| {
                    gs.settings.models_error = (gs.settings.models_error.0 + 1, why);
                    true
                });
                let _ = tx.send(done);
                let _ = proxy.send_event(AppEvent::Wake);
            }
            let available = listed.unwrap_or_default();
            let _ = st2.events.send(ServerEvent::ModelInfo { current: client.model.clone(), available });
        });
    }

    /// Composer mode selector. The core owns the mode; the page just picks it.
    pub(super) fn on_mode(&mut self, mode: PermissionMode) -> bool {
        let granted = self.st.set_perm_mode(mode);
        self.gs.perm_mode = mode;
        // Switching to turbo answers whatever was blocking,
        // so no modal (shown or queued) may outlive the grant.
        for id in &granted {
            self.gs.finish_approval(id);
        }
        gui_log(&format!("[gui] permission mode -> {} ({} prompt(s) released)", mode.as_str(), granted.len()));
        self.gs.push(EntryKind::System, mode.note());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T-052: when no models come back, the page is told why, with the
    /// provider's own error text.
    #[test]
    fn load_models_says_why_none_came_back() {
        let url = "http://127.0.0.1:9/v1";
        assert_eq!(models_error(&Ok(vec!["m1".into()]), url), None);
        let err = models_error(&Err(anyhow::anyhow!("GET /models: 401 Unauthorized: invalid api key")), url).unwrap();
        assert!(err.contains("401 Unauthorized: invalid api key"), "{err}");
        let empty = models_error(&Ok(Vec::new()), url).unwrap();
        assert!(empty.contains("http://127.0.0.1:9/v1/models listed no models"), "{empty}");
    }
}
