//! One authenticated envelope per Workspace. The KV version is the opaque
//! compare-and-set token. Clients refer only to the revision inside the envelope.
use super::{DENIED, SIGN_IN, authorize, error};
use cell_sdk::{Method, Request, Response, resources};
use history::{Error, INPUT, Result};
use serde::{Deserialize, Serialize};
use th_secrets::{Entries, Entry, MAX_ENTRIES, new_id, valid_name, valid_value};
use zeroize::{Zeroize, Zeroizing};

const KV_KEY: &str = "team-harness/secrets/v1";
pub(super) const CONFLICT: Error = Error::new(
    409,
    "secrets_conflict",
    "Refresh the team table and review the change.",
);
const UNAVAILABLE: Error = Error::new(
    503,
    "secrets_unavailable",
    "Cannot verify the team Secrets table.",
);
pub(super) const UNKNOWN: Error = Error::new(
    503,
    "secrets_write_unknown",
    "Check the original operation before another write.",
);
const LIMIT: Error = Error::new(
    413,
    "size_limit",
    "Reduce the team Secrets table or request size.",
);

pub(super) trait Store {
    async fn load(&self) -> Result<Option<resources::Entry<Record>>>;
    async fn save(&self, version: Option<&str>, next: &Record) -> Result<()>;
}

pub(super) struct WorkspaceKv;

impl Store for WorkspaceKv {
    async fn load(&self) -> Result<Option<resources::Entry<Record>>> {
        resources::workspace()
            .map_err(|_| UNAVAILABLE)?
            .kv()
            .get_entry(KV_KEY)
            .await
            .map_err(|_| UNAVAILABLE)
    }

    async fn save(&self, version: Option<&str>, next: &Record) -> Result<()> {
        let options = resources::SetOptions {
            if_version: version,
            if_absent: version.is_none(),
            ..Default::default()
        };
        resources::workspace()
            .map_err(|_| UNAVAILABLE)?
            .kv()
            .set_with(KV_KEY, next, options)
            .await
            .map(|_| ())
            .map_err(|error| match error.status {
                _ if error.name == "outcome_unknown" => UNKNOWN,
                409 | 412 => CONFLICT,
                413 => LIMIT,
                _ => UNKNOWN,
            })
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    revision: String,
    receipt: Option<Receipt>,
    declarations: Vec<String>,
    snapshot: String,
    envelope: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
struct Receipt {
    account_id: String,
    operation_id: String,
}

struct Member {
    workspace: String,
    account: String,
    role: String,
}

impl Member {
    fn verify(request: &Request, read: &impl Fn(&str) -> Result<String>) -> Result<Self> {
        let user = request.user().ok_or(SIGN_IN)?;
        let workspace = read("TH_WORKSPACE_ID")?;
        let write = request.method() == &Method::Post;
        let account = authorize(request, &read("TH_REALM_ID")?, &workspace, write)?;
        let (_, role) = user.workspace.ok_or(DENIED)?;
        Ok(Self {
            workspace,
            account: account.to_owned(),
            role: role.to_owned(),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Set,
    Delete,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    operation_id: String,
    expected_revision: String,
    action: Action,
    name: String,
    value: Option<String>,
    declarations: Option<Vec<String>>,
}

impl Drop for Change {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

impl Change {
    fn parse(body: &[u8]) -> Result<Self> {
        if body.len() > 384 * 1024 {
            return Err(LIMIT);
        }
        let mut change: Self = serde_json::from_slice(body).map_err(|_| INPUT)?;
        if !valid_name(&change.name)
            || change.operation_id.is_empty()
            || change.operation_id.len() > 128
            || !change
                .operation_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || change
                .expected_revision
                .parse::<u64>()
                .map_err(|_| INPUT)?
                .to_string()
                != change.expected_revision
            || matches!(change.action, Action::Set) != change.value.is_some()
            || change.value.as_ref().is_some_and(|v| !valid_value(v))
        {
            return Err(INPUT);
        }
        if let Some(names) = &mut change.declarations {
            if names.len() > MAX_ENTRIES || names.iter().any(|name| !valid_name(name)) {
                return Err(INPUT);
            }
            names.sort_unstable();
            if names.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(INPUT);
            }
        }
        Ok(change)
    }

    fn apply(mut self, member: &Member, current: Table) -> Result<Table> {
        let Table {
            record,
            mut entries,
            ..
        } = current;
        if self.expected_revision != record.revision
            || record
                .receipt
                .as_ref()
                .is_some_and(|r| r.operation_id == self.operation_id)
        {
            return Err(CONFLICT);
        }
        match self.action {
            Action::Set => {
                let id = entries.get(&self.name).map_or_else(
                    || new_id().map_err(|_| UNAVAILABLE),
                    |old| Ok(old.id.clone()),
                )?;
                let value = self.value.take().ok_or(INPUT)?;
                entries.insert(self.name.clone(), Entry { id, value });
            }
            Action::Delete => {
                entries.remove(&self.name).ok_or(Error::new(
                    404,
                    "secret_not_found",
                    "Check the name against the current team table.",
                ))?;
            }
        }
        let revision = record
            .revision
            .parse::<u64>()
            .ok()
            .and_then(|v| v.checked_add(1))
            .ok_or(UNAVAILABLE)?;
        let receipt = Receipt {
            account_id: member.account.clone(),
            operation_id: self.operation_id.clone(),
        };
        let declarations = self.declarations.take().unwrap_or(record.declarations);
        Table::seal(
            &member.workspace,
            revision,
            Some(receipt),
            declarations,
            entries,
        )
    }
}

struct Table {
    record: Record,
    key: Zeroizing<String>,
    entries: Entries,
}

impl Record {
    fn metadata(&self, workspace: &str) -> Result<Vec<u8>> {
        serde_json::to_vec(&(workspace, &self.revision, &self.receipt, &self.declarations))
            .map_err(|_| UNAVAILABLE)
    }

    fn verify(self, workspace: &str, kek: &str) -> Result<Table> {
        let key = th_secrets::unwrap_key(&self.envelope, kek, &self.metadata(workspace)?)
            .map_err(|_| UNAVAILABLE)?;
        let entries = th_secrets::open(workspace, &self.revision, &self.snapshot, &key)
            .map_err(|_| UNAVAILABLE)?;
        Ok(Table {
            record: self,
            key,
            entries,
        })
    }
}

impl Table {
    fn seal(
        workspace: &str,
        revision: u64,
        receipt: Option<Receipt>,
        declarations: Vec<String>,
        entries: Entries,
    ) -> Result<Self> {
        let revision = revision.to_string();
        let (snapshot, key) =
            th_secrets::seal(workspace, &revision, &entries).map_err(|err| match err {
                th_secrets::Error::TooLarge => LIMIT,
                _ => UNAVAILABLE,
            })?;
        let record = Record {
            revision,
            receipt,
            declarations,
            snapshot,
            envelope: String::new(),
        };
        Ok(Self {
            record,
            key: Zeroizing::new(key),
            entries,
        })
    }

    async fn persist(
        &mut self,
        workspace: &str,
        kek: &str,
        store: &impl Store,
        version: Option<&str>,
    ) -> Result<()> {
        self.record.envelope =
            th_secrets::wrap_key(&self.key, kek, &self.record.metadata(workspace)?)
                .map_err(|_| UNAVAILABLE)?;
        match store.save(version, &self.record).await {
            // Only an exact read-back can prove success after an ambiguous commit.
            Err(UNKNOWN)
                if store
                    .load()
                    .await
                    .is_ok_and(|v| v.is_some_and(|e| e.value == self.record)) =>
            {
                Ok(())
            }
            outcome => outcome,
        }
    }

    fn deliver(&self, member: &Member) -> Response {
        let record = &self.record;
        let missing: Vec<_> = record
            .declarations
            .iter()
            .filter(|n| !self.entries.contains_key(*n))
            .collect();
        let report = Report {
            workspace_id: &member.workspace,
            account_id: &member.account,
            role: &member.role,
            revision: &record.revision,
            declarations: &record.declarations,
            missing,
        };
        if !matches!(member.role.as_str(), "owner" | "editor") {
            return Response::json(200, &report);
        }
        let last_request_id = record
            .receipt
            .as_ref()
            .filter(|r| r.account_id == member.account)
            .map(|r| r.operation_id.as_str());
        Response::json(
            200,
            &Delivery {
                report,
                snapshot: &record.snapshot,
                key: &self.key,
                last_request_id,
            },
        )
    }
}

#[derive(Serialize)]
struct Report<'a> {
    workspace_id: &'a str,
    account_id: &'a str,
    role: &'a str,
    revision: &'a str,
    declarations: &'a [String],
    missing: Vec<&'a String>,
}

#[derive(Serialize)]
struct Delivery<'a> {
    #[serde(flatten)]
    report: Report<'a>,
    snapshot: &'a str,
    key: &'a str,
    last_request_id: Option<&'a str>,
}

pub(super) async fn handle(
    request: Request,
    read: &impl Fn(&str) -> Result<String>,
    store: &impl Store,
) -> Result<Response> {
    if !matches!(request.method(), Method::Get | Method::Post) {
        return Ok(error(Error::new(
            405,
            "method_not_allowed",
            "Check the HTTP method.",
        ))
        .with_header("allow", "GET, POST"));
    }
    let member = Member::verify(&request, read);
    let write = request.method() == &Method::Post;
    let invalid = request.query().is_some() || (!write && !request.body().is_empty());
    let body = Zeroizing::new(request.into_body());
    let member = member?;
    if invalid {
        return Err(INPUT);
    }
    let change = write.then(|| Change::parse(&body)).transpose()?;
    drop(body);

    let workspace = &member.workspace;
    let kek = Zeroizing::new(read("TH_SECRETS_KEK")?);
    let (mut table, version) = match store.load().await? {
        Some(entry) if !entry.version.is_empty() && entry.expires_at.is_none() => {
            (entry.value.verify(workspace, &kek)?, Some(entry.version))
        }
        Some(_) => return Err(UNAVAILABLE),
        None => (
            Table::seal(workspace, 0, None, vec![], Entries::new())?,
            None,
        ),
    };
    if let Some(change) = change {
        table = change.apply(&member, table)?;
        table
            .persist(workspace, &kek, store, version.as_deref())
            .await?;
    } else if version.is_none() && matches!(member.role.as_str(), "owner" | "editor") {
        // Only the first eligible request initializes an empty table. A concurrent
        // writer may have initialized it first, in which case read the winner once.
        match table.persist(workspace, &kek, store, None).await {
            Err(CONFLICT) => {
                table = store
                    .load()
                    .await?
                    .ok_or(UNAVAILABLE)?
                    .value
                    .verify(workspace, &kek)?;
            }
            result => result?,
        }
    }
    Ok(table.deliver(&member))
}
