//! Optional account sync, ported from sync.js. Everything that leaves this
//! machine is encrypted first with the account's data key (DEK); the server
//! only stores ciphertext. The DEK is uploaded wrapped with a key derived
//! from the master password, so another device that knows the password can
//! unwrap it and the server cannot.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use vault::{PasswordChange, Sealed, Vault};

use crate::account::{
    self, ACCOUNT_META, Account, LAST_VERSION_META, Urls, read_account, read_urls,
};
use crate::api::{ApiError, ApiRequest, Method, Transport, api_result};
use crate::engine;
use crate::record::random_bytes;

pub type SharedVault = Arc<Mutex<Vault>>;
pub type Notify = Arc<dyn Fn(&str, Value) + Send + Sync>;
pub type OpenUrl = Arc<dyn Fn(&str) + Send + Sync>;

const SIGNIN_TTL_MS: i64 = 10 * 60 * 1000;
const AUTO_SYNC_INTERVAL: Duration = Duration::from_secs(5 * 60);
const DEFAULT_DEBOUNCE_MS: u64 = 4000;
const UNLOCK_DELAY_MS: u64 = 1500;
const LINK_DELAY_MS: u64 = 100;
const STALE_LINK: &str = "Sign-in link was stale or did not match — try again";
const SIGNED_OUT: &str = "This device was signed out";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the sync service needs from the app around it.
pub struct SyncHooks {
    /// Sends an event to the renderer (`account:changed`, `hosts:changed`...).
    pub notify: Notify,
    /// Opens a URL in the user's browser.
    pub open_url: OpenUrl,
    /// Shown on the sign-in page so the user knows which device they link.
    pub device_name: String,
}

struct PendingSignIn {
    verifier: String,
    state: String,
    expires_at: i64,
}

struct PendingCrypto {
    partial: Account,
    crypto: Value,
}

#[derive(Default)]
struct State {
    pending_sign_in: Option<PendingSignIn>,
    pending_crypto: Option<PendingCrypto>,
    syncing: bool,
    last_error: Option<String>,
    last_sync_at: Option<i64>,
    debounce: Option<JoinHandle<()>>,
    interval: Option<JoinHandle<()>>,
}

struct Inner {
    vault: SharedVault,
    transport: Arc<dyn Transport>,
    hooks: SyncHooks,
    defaults: Urls,
    runtime: Handle,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct SyncService(Arc<Inner>);

fn scrypt_params() -> Value {
    json!({ "N": 131072, "r": 8, "p": 1 })
}

fn wire_envelope(sealed: &Sealed) -> Value {
    json!({ "iv": sealed.iv, "auth_tag": sealed.auth_tag, "ciphertext": sealed.ciphertext })
}

fn envelope_from_wire(wrapped: &Value) -> Option<Sealed> {
    Some(Sealed {
        iv: wrapped.get("iv")?.as_str()?.to_owned(),
        auth_tag: wrapped.get("auth_tag")?.as_str()?.to_owned(),
        ciphertext: wrapped.get("ciphertext")?.as_str()?.to_owned(),
    })
}

fn dek_of(value: &Value) -> Option<String> {
    value.get("dek")?.as_str().map(str::to_owned)
}

impl SyncService {
    pub fn new(
        vault: SharedVault,
        transport: Arc<dyn Transport>,
        hooks: SyncHooks,
        defaults: Urls,
        runtime: Handle,
    ) -> Self {
        Self(Arc::new(Inner {
            vault,
            transport,
            hooks,
            defaults,
            runtime,
            state: Mutex::new(State::default()),
        }))
    }

    fn notify(&self, channel: &str, payload: Value) {
        (self.0.hooks.notify)(channel, payload);
    }

    fn emit_status(&self) {
        self.notify("account:changed", self.status());
    }

    pub fn vault(&self) -> &SharedVault {
        &self.0.vault
    }

    /// Runs `work` against the vault on a blocking thread.
    pub(crate) async fn with_vault<T, F>(&self, work: F) -> Result<T, ApiError>
    where
        F: FnOnce(&mut Vault) -> T + Send + 'static,
        T: Send + 'static,
    {
        let vault = self.0.vault.clone();
        self.0
            .runtime
            .spawn_blocking(move || work(&mut lock(&vault)))
            .await
            .map_err(|err| ApiError::local(format!("vault task failed: {err}")))
    }

    pub fn is_unlocked(&self) -> bool {
        lock(&self.0.vault).is_unlocked()
    }

    pub fn account(&self) -> Option<Account> {
        read_account(&lock(&self.0.vault))
    }

    pub fn urls(&self) -> Urls {
        read_urls(&lock(&self.0.vault), &self.0.defaults)
    }

    pub fn set_urls(&self, urls: &Value) -> Result<Value, String> {
        account::write_urls(&lock(&self.0.vault), urls).map_err(|e| e.to_string())?;
        Ok(self.status())
    }

    /// One call to the sync API, as sync.js's `api()`.
    pub async fn api(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Result<Value, ApiError> {
        let request = ApiRequest {
            method,
            url: format!("{}{path}", self.urls().api_url),
            token: token.map(str::to_owned),
            body,
        };
        let reply = self
            .0
            .transport
            .send(request)
            .await
            .map_err(ApiError::local)?;
        api_result(reply)
    }

    pub fn status(&self) -> Value {
        let (account, urls, last_version) = {
            let vault = lock(&self.0.vault);
            if !vault.is_unlocked() {
                return json!({ "unlocked": false, "linked": false });
            }
            (
                read_account(&vault),
                read_urls(&vault, &self.0.defaults),
                account::last_version(&vault),
            )
        };
        let state = lock(&self.0.state);
        let signing_in = state
            .pending_sign_in
            .as_ref()
            .is_some_and(|p| p.expires_at > now_ms());
        json!({
            "unlocked": true,
            "linked": account.is_some(),
            "needsPassword": state.pending_crypto.is_some(),
            "signingIn": signing_in,
            "clerkUserId": account.as_ref().and_then(|a| a.clerk_user_id.clone()).unwrap_or(Value::Null),
            "deviceId": account.as_ref().and_then(|a| a.device_id.clone()).unwrap_or(Value::Null),
            "lastVersion": last_version,
            "lastSyncAt": state.last_sync_at,
            "syncing": state.syncing,
            "lastError": state.last_error,
            "apiUrl": urls.api_url,
            "connectUrl": urls.connect_url,
        })
    }

    // --- sign-in (PKCE-style device link) -----------------------------------

    pub fn start_sign_in(&self) -> Result<(), String> {
        if !self.is_unlocked() {
            return Err("Unlock the vault first".into());
        }
        let verifier = account::base64url(&random_bytes::<32>()?);
        let state = account::base64url(&random_bytes::<16>()?);
        let challenge = account::challenge(&verifier);
        let url = format!(
            "{}/connect?challenge={challenge}&state={state}&device={}",
            self.urls().connect_url,
            account::encode_uri_component(&self.0.hooks.device_name)
        );
        lock(&self.0.state).pending_sign_in = Some(PendingSignIn {
            verifier,
            state,
            expires_at: now_ms() + SIGNIN_TTL_MS,
        });
        (self.0.hooks.open_url)(&url);
        self.emit_status();
        Ok(())
    }

    /// Handles `sshclient://signed-in?code=...&state=...` from the browser.
    pub async fn handle_deep_link(&self, raw_url: &str) {
        let Ok(url) = url::Url::parse(raw_url) else {
            return;
        };
        if url.scheme() != "sshclient" || url.host_str() != Some("signed-in") {
            return;
        }
        let query = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
                .filter(|value| !value.is_empty())
        };
        let (Some(code), Some(state)) = (query("code"), query("state")) else {
            return;
        };

        let verifier = {
            let mut guard = lock(&self.0.state);
            let pending = guard.pending_sign_in.take();
            match pending {
                Some(p) if p.expires_at >= now_ms() && p.state == state => p.verifier,
                _ => {
                    guard.last_error = Some(STALE_LINK.into());
                    drop(guard);
                    self.emit_status();
                    return;
                }
            }
        };

        let outcome = self.complete_sign_in(&code, &verifier).await;
        lock(&self.0.state).last_error = outcome.err().map(|e| e.message);
        self.emit_status();
    }

    async fn complete_sign_in(&self, code: &str, verifier: &str) -> Result<(), ApiError> {
        let grant = self
            .api(
                Method::Post,
                "/v1/auth/device/complete",
                None,
                Some(json!({ "code": code, "code_verifier": verifier })),
            )
            .await?;
        let token = grant
            .get("token")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::local("Sign-in did not return a device token"))?;
        let partial = Account {
            token: token.to_owned(),
            device_id: grant.get("device_id").cloned().filter(|v| !v.is_null()),
            clerk_user_id: grant.get("clerk_user_id").cloned().filter(|v| !v.is_null()),
            dek: String::new(),
        };
        self.ensure_crypto(partial).await
    }

    // --- DEK bootstrap -------------------------------------------------------

    /// Fetches or creates the account's wrapped DEK. The first device mints
    /// one; later devices unwrap it with the vault key when the master
    /// password matches, or ask for the password used when sync was enabled.
    async fn ensure_crypto(&self, partial: Account) -> Result<(), ApiError> {
        let meta = match self
            .api(Method::Get, "/v1/crypto", Some(&partial.token), None)
            .await
        {
            Ok(meta) => meta,
            Err(err) if err.status == Some(404) => return self.mint_dek(partial).await,
            Err(err) => return Err(err),
        };

        let salt = self
            .with_vault(|v| v.salt_bytes())
            .await??
            .map(|s| account::base64(&s));
        let envelope = meta.get("wrapped_dek").and_then(envelope_from_wire);
        let same_salt =
            salt.is_some() && meta.get("kdf_salt").and_then(Value::as_str) == salt.as_deref();
        if same_salt && let Some(envelope) = envelope {
            let unwrapped = self
                .with_vault(move |v| v.unwrap_with_vault_key(&envelope))
                .await?;
            if let Some(dek) = unwrapped.ok().as_ref().and_then(dek_of) {
                return self.finish_link(Account { dek, ..partial }).await;
            }
        }

        lock(&self.0.state).pending_crypto = Some(PendingCrypto {
            partial,
            crypto: meta,
        });
        self.emit_status();
        Ok(())
    }

    async fn mint_dek(&self, partial: Account) -> Result<(), ApiError> {
        let dek = account::base64(&random_bytes::<32>()?);
        let to_wrap = json!({ "dek": dek });
        let (wrapped, salt) = self
            .with_vault(move |v| -> vault::Result<_> {
                let salt = v
                    .salt_bytes()?
                    .ok_or_else(|| vault::VaultError::invalid("Vault not set up"))?;
                Ok((v.wrap_with_vault_key(&to_wrap)?, salt))
            })
            .await??;
        self.api(
            Method::Put,
            "/v1/crypto",
            Some(&partial.token),
            Some(json!({
                "kdf": "scrypt",
                "kdf_salt": account::base64(&salt),
                "kdf_params": scrypt_params(),
                "wrapped_dek": wire_envelope(&wrapped),
            })),
        )
        .await?;
        self.finish_link(Account { dek, ..partial }).await
    }

    /// Second-device path: the user typed the password sync was set up with.
    pub async fn complete_crypto_with_password(&self, password: String) -> Result<(), String> {
        let (crypto, partial) = {
            let state = lock(&self.0.state);
            let pending = state
                .pending_crypto
                .as_ref()
                .ok_or_else(|| "No pending sync setup".to_owned())?;
            (pending.crypto.clone(), pending.partial.clone())
        };
        let incorrect = || "Incorrect sync password".to_owned();
        let salt = crypto
            .get("kdf_salt")
            .and_then(Value::as_str)
            .and_then(account::decode_base64)
            .ok_or_else(incorrect)?;
        let envelope = crypto
            .get("wrapped_dek")
            .and_then(envelope_from_wire)
            .ok_or_else(incorrect)?;
        let dek = self
            .0
            .runtime
            .spawn_blocking(move || -> Option<String> {
                let kek = vault::derive_key(&password, &salt).ok()?;
                dek_of(&vault::unwrap_with_key(&kek, &envelope).ok()?)
            })
            .await
            .map_err(|err| err.to_string())?
            .ok_or_else(incorrect)?;

        lock(&self.0.state).pending_crypto = None;
        self.finish_link(Account { dek, ..partial })
            .await
            .map_err(|e| e.message)?;
        self.emit_status();
        Ok(())
    }

    async fn finish_link(&self, account: Account) -> Result<(), ApiError> {
        let stored = serde_json::to_value(&account).map_err(|e| ApiError::local(e.to_string()))?;
        self.with_vault(move |v| -> vault::Result<()> {
            v.meta_set_secret(ACCOUNT_META, Some(&stored))?;
            v.set_meta(LAST_VERSION_META, "0")?;
            v.sync_state_clear()
        })
        .await??;
        self.schedule_sync_in(LINK_DELAY_MS);
        Ok(())
    }

    // --- master password -------------------------------------------------

    /// Changes the master password. When linked, the DEK is re-wrapped under
    /// the new password on the server first, so other devices keep working;
    /// the vault is only rewritten once the server has it.
    pub async fn change_master_password(&self, current: String, new: String) -> Result<(), String> {
        let account = self.account();
        let change: PasswordChange = self
            .with_vault(move |v| v.prepare_password_change(&current, &new))
            .await
            .map_err(|e| e.message)?
            .map_err(|e| e.to_string())?;

        if let Some(account) = account {
            let wrapped = vault::wrap_with_key(change.new_key(), &json!({ "dek": account.dek }))
                .map_err(|e| e.to_string())?;
            self.api(
                Method::Put,
                "/v1/crypto",
                Some(&account.token),
                Some(json!({
                    "kdf": "scrypt",
                    "kdf_salt": account::base64(change.new_salt()),
                    "kdf_params": scrypt_params(),
                    "wrapped_dek": wire_envelope(&wrapped),
                    "replace": true,
                })),
            )
            .await
            .map_err(|e| e.message)?;
        }

        self.with_vault(move |v| v.commit_password_change(change))
            .await
            .map_err(|e| e.message)?
            .map_err(|e| e.to_string())
    }

    // --- sync engine ---------------------------------------------------------

    /// Pulls, then pushes. Returns the status afterwards.
    pub async fn sync_now(&self) -> Value {
        let Some(account) = self.account() else {
            return self.status();
        };
        {
            let mut state = lock(&self.0.state);
            if state.syncing {
                drop(state);
                return self.status();
            }
            state.syncing = true;
        }
        self.emit_status();

        let outcome = engine::run(self, &account).await;
        let error = match outcome {
            Ok(report) => {
                lock(&self.0.state).last_sync_at = Some(now_ms());
                self.announce(&report.changed_types).await;
                report.oversized_message()
            }
            Err(err) if err.status == Some(401) => {
                // Token revoked from another device: unlink here too.
                let _ = self
                    .with_vault(|v| -> vault::Result<()> {
                        v.meta_set_secret(ACCOUNT_META, None)?;
                        v.sync_state_clear()
                    })
                    .await;
                Some(SIGNED_OUT.to_owned())
            }
            Err(err) => Some(err.message),
        };
        {
            let mut state = lock(&self.0.state);
            state.last_error = error;
            state.syncing = false;
        }
        self.emit_status();
        self.status()
    }

    async fn announce(&self, changed: &[String]) {
        if changed.is_empty() {
            return;
        }
        let has = |kind: &str| changed.iter().any(|k| k == kind);
        if has("host")
            && let Ok(Ok(hosts)) = self.with_vault(|v| v.list_hosts()).await
        {
            self.notify("hosts:changed", json!({ "hosts": hosts }));
        }
        if has("key")
            && let Ok(Ok(keys)) = self.with_vault(|v| v.list_keys()).await
        {
            self.notify("keys:changed", json!({ "keys": keys }));
        }
        self.notify("sync:applied", json!({ "types": changed }));
    }

    pub fn schedule_sync(&self) {
        self.schedule_sync_in(DEFAULT_DEBOUNCE_MS);
    }

    pub fn schedule_sync_in(&self, delay_ms: u64) {
        if self.account().is_none() {
            return;
        }
        let service = self.clone();
        let task = self.0.runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            service.sync_now().await;
        });
        if let Some(previous) = lock(&self.0.state).debounce.replace(task) {
            previous.abort();
        }
    }

    pub async fn sign_out(&self) -> Result<(), String> {
        if let Some(account) = self.account() {
            // Best effort: the token may already be revoked server-side.
            let _ = self
                .api(
                    Method::Post,
                    "/v1/auth/device/signout",
                    Some(&account.token),
                    None,
                )
                .await;
        }
        self.with_vault(|v| -> vault::Result<()> {
            v.meta_set_secret(ACCOUNT_META, None)?;
            v.set_meta(LAST_VERSION_META, "0")?;
            v.sync_state_clear()
        })
        .await
        .map_err(|e| e.message)?
        .map_err(|e| e.to_string())?;
        {
            let mut state = lock(&self.0.state);
            state.pending_crypto = None;
            state.pending_sign_in = None;
            state.last_error = None;
            state.last_sync_at = None;
        }
        self.emit_status();
        Ok(())
    }

    pub fn on_vault_unlocked(&self) {
        self.schedule_sync_in(UNLOCK_DELAY_MS);
        let service = self.clone();
        let interval = self.0.runtime.spawn(async move {
            let mut ticker = tokio::time::interval(AUTO_SYNC_INTERVAL);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                service.schedule_sync_in(0);
            }
        });
        if let Some(previous) = lock(&self.0.state).interval.replace(interval) {
            previous.abort();
        }
    }

    pub fn on_vault_locked(&self) {
        let mut state = lock(&self.0.state);
        if let Some(task) = state.interval.take() {
            task.abort();
        }
        if let Some(task) = state.debounce.take() {
            task.abort();
        }
        state.pending_crypto = None;
        state.pending_sign_in = None;
    }
}
