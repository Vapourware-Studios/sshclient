//! One sync pass, as `syncNow` in sync.js: pull everything newer than the
//! cursor, then push every local record whose hash moved and a tombstone
//! for every record that disappeared locally.
//!
//! Conflict policy: a local edit made since the last sync wins. It is pushed
//! with a higher version and the other devices converge to it.

use indexmap::IndexMap;
use serde_json::{Value, json};
use vault::{SyncItem, SyncState};

use crate::account::{Account, LAST_VERSION_META, last_version};
use crate::api::{ApiError, Method};
use crate::canonical::hash_payload;
use crate::record::{Ciphertext, Dek, decode_dek, decrypt_record, encrypt_record};
use crate::sync::SyncService;

pub const PUSH_BATCH_SIZE: usize = 200;
pub const MAX_RECORD_BYTES: usize = 128 * 1024;
const SKIPPED_TYPE: &str = "session_history";

pub struct Report {
    pub changed_types: Vec<String>,
    pub oversized: usize,
}

impl Report {
    pub fn oversized_message(&self) -> Option<String> {
        (self.oversized > 0).then(|| {
            format!(
                "{} record(s) too large to sync (over {} KiB) and were skipped",
                self.oversized,
                MAX_RECORD_BYTES / 1024
            )
        })
    }

    fn changed(&mut self, kind: &str) {
        if !self.changed_types.iter().any(|k| k == kind) {
            self.changed_types.push(kind.to_owned());
        }
    }
}

struct Local {
    item: SyncItem,
    hash: String,
}

struct Outgoing {
    kind: String,
    id: String,
    hash: Option<String>,
    body: Value,
}

fn key(kind: &str, id: &str) -> String {
    format!("{kind}:{id}")
}

fn malformed() -> ApiError {
    ApiError::local("The sync server sent a malformed reply")
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, ApiError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(malformed)
}

fn version(value: &Value) -> Result<i64, ApiError> {
    value
        .get("version")
        .and_then(Value::as_f64)
        .map(|v| v as i64)
        .ok_or_else(malformed)
}

pub async fn run(service: &SyncService, account: &Account) -> Result<Report, ApiError> {
    let dek = decode_dek(&account.dek)?;
    let (items, states, since) = service
        .with_vault(|v| -> vault::Result<_> {
            Ok((v.sync_enumerate()?, v.sync_state_all()?, last_version(v)))
        })
        .await??;

    let mut local: IndexMap<String, Local> = items
        .into_iter()
        .map(|item| {
            let hash = hash_payload(&item.payload);
            (key(&item.kind, &item.id), Local { item, hash })
        })
        .collect();
    let mut state: IndexMap<String, SyncState> = states
        .into_iter()
        .map(|s| (key(&s.kind, &s.id), s))
        .collect();
    let mut report = Report {
        changed_types: Vec::new(),
        oversized: 0,
    };

    let since = pull(
        service,
        account,
        &dek,
        since,
        &mut local,
        &mut state,
        &mut report,
    )
    .await?;
    service
        .with_vault(move |v| v.set_meta(LAST_VERSION_META, &since.to_string()))
        .await??;

    push(service, account, &dek, &local, &state, &mut report).await?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
async fn pull(
    service: &SyncService,
    account: &Account,
    dek: &Dek,
    mut since: i64,
    local: &mut IndexMap<String, Local>,
    state: &mut IndexMap<String, SyncState>,
    report: &mut Report,
) -> Result<i64, ApiError> {
    loop {
        let page = service
            .api(
                Method::Get,
                &format!("/v1/sync/records?since={since}"),
                Some(&account.token),
                None,
            )
            .await?;
        let records = page
            .get("records")
            .and_then(Value::as_array)
            .ok_or_else(malformed)?;
        for remote in records {
            apply_remote(service, dek, remote, local, state, report).await?;
        }
        if let Some(last) = records.last() {
            since = since.max(version(last)?);
        }
        let has_more = page
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !has_more {
            let latest = page
                .get("latest_version")
                .and_then(Value::as_f64)
                .map_or(since, |v| v as i64);
            return Ok(since.max(latest));
        }
    }
}

async fn apply_remote(
    service: &SyncService,
    dek: &Dek,
    remote: &Value,
    local: &mut IndexMap<String, Local>,
    state: &mut IndexMap<String, SyncState>,
    report: &mut Report,
) -> Result<(), ApiError> {
    let kind = text(remote, "type")?.to_owned();
    if kind == SKIPPED_TYPE {
        return Ok(());
    }
    let id = text(remote, "id")?.to_owned();
    let remote_version = version(remote)?;
    let entry = key(&kind, &id);
    let known = state.get(&entry);
    if known.is_some_and(|k| k.server_version >= remote_version) {
        return Ok(());
    }
    let local_dirty = local
        .get(&entry)
        .is_some_and(|item| known.is_none_or(|k| k.payload_hash != item.hash));
    if local_dirty {
        return Ok(());
    }

    if remote
        .get("deleted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let had_local = local.shift_remove(&entry).is_some();
        let (k, i) = (kind.clone(), id.clone());
        service
            .with_vault(move |v| -> vault::Result<()> {
                if had_local {
                    v.sync_delete_local(&k, &i)?;
                }
                v.sync_state_delete(&k, &i)
            })
            .await??;
        if had_local {
            report.changed(&kind);
        }
        state.shift_remove(&entry);
        return Ok(());
    }

    let sealed: Ciphertext = serde_json::from_value(remote.clone()).map_err(|_| malformed())?;
    let payload = decrypt_record(dek, &kind, &id, &sealed)?;
    let hash = hash_payload(&payload);
    let (k, i, p, h) = (kind.clone(), id.clone(), payload.clone(), hash.clone());
    service
        .with_vault(move |v| -> vault::Result<()> {
            v.sync_apply(&k, &i, &p)?;
            v.sync_state_set(&k, &i, &h, remote_version)
        })
        .await??;
    local.insert(
        entry.clone(),
        Local {
            item: SyncItem {
                kind: kind.clone(),
                id: id.clone(),
                payload,
            },
            hash: hash.clone(),
        },
    );
    state.insert(
        entry,
        SyncState {
            kind: kind.clone(),
            id,
            payload_hash: hash,
            server_version: remote_version,
        },
    );
    report.changed(&kind);
    Ok(())
}

fn outgoing(
    dek: &Dek,
    local: &IndexMap<String, Local>,
    state: &IndexMap<String, SyncState>,
    report: &mut Report,
) -> Result<Vec<Outgoing>, ApiError> {
    let mut out = Vec::new();
    for (entry, Local { item, hash }) in local {
        if state.get(entry).is_some_and(|k| &k.payload_hash == hash) {
            continue;
        }
        let (sealed, size) = encrypt_record(dek, &item.kind, &item.id, &item.payload)?;
        if size > MAX_RECORD_BYTES {
            report.oversized += 1;
            continue;
        }
        out.push(Outgoing {
            kind: item.kind.clone(),
            id: item.id.clone(),
            hash: Some(hash.clone()),
            body: json!({
                "type": item.kind,
                "id": item.id,
                "iv": sealed.iv,
                "auth_tag": sealed.auth_tag,
                "ciphertext": sealed.ciphertext,
            }),
        });
    }
    // Synced before but gone locally: tell the server.
    for (entry, known) in state {
        if !local.contains_key(entry) {
            out.push(Outgoing {
                kind: known.kind.clone(),
                id: known.id.clone(),
                hash: None,
                body: json!({ "type": known.kind, "id": known.id, "deleted": true }),
            });
        }
    }
    Ok(out)
}

async fn push(
    service: &SyncService,
    account: &Account,
    dek: &Dek,
    local: &IndexMap<String, Local>,
    state: &IndexMap<String, SyncState>,
    report: &mut Report,
) -> Result<(), ApiError> {
    let pending = outgoing(dek, local, state, report)?;
    for batch in pending.chunks(PUSH_BATCH_SIZE) {
        let records: Vec<&Value> = batch.iter().map(|o| &o.body).collect();
        let reply = service
            .api(
                Method::Post,
                "/v1/sync/records",
                Some(&account.token),
                Some(json!({ "records": records })),
            )
            .await?;
        let results = reply
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut updates = Vec::new();
        for result in &results {
            let (Ok(kind), Ok(id)) = (text(result, "type"), text(result, "id")) else {
                continue;
            };
            let Some(sent) = batch.iter().find(|o| o.kind == kind && o.id == id) else {
                continue;
            };
            let server_version = version(result).ok();
            updates.push((
                sent.kind.clone(),
                sent.id.clone(),
                sent.hash.clone(),
                server_version,
            ));
        }
        // The cursor is deliberately not advanced past the push: another
        // device may have written in between, and the next pull re-walks our
        // own writes (skipped through sync_state) to find them.
        service
            .with_vault(move |v| -> vault::Result<()> {
                for (kind, id, hash, server_version) in updates {
                    match (hash, server_version) {
                        (None, _) => v.sync_state_delete(&kind, &id)?,
                        (Some(hash), Some(server_version)) => {
                            v.sync_state_set(&kind, &id, &hash, server_version)?
                        }
                        (Some(_), None) => {}
                    }
                }
                Ok(())
            })
            .await??;
    }
    Ok(())
}
