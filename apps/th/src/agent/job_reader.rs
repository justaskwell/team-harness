//! One local registration may read one explicitly addressed workspace receipt.
use super::{
    Binding, Registry, claude, directory,
    store::{denied, now},
};
use crate::{Result, Workspace, workspace};
use serde_json::Value;
use std::path::Path;

fn reader<'a>(reg: &'a Registry, revision: &str) -> Result<&'a Binding> {
    let mut rows = reg.peers.iter().filter(|p| p.profile.revision == revision);
    let p = rows.next().ok_or_else(denied)?;
    if rows.next().is_some()
        || !th_mailbox::valid_id(revision)
        || p.profile.account_id != "local"
        || p.profile.device_id != reg.device
        || !p.binding.project_mcp()
        || !th_mailbox::valid_id(&p.binding.thread)
    {
        return Err(denied());
    }
    Ok(&p.binding)
}

fn project_matches(b: &Binding, root: &Path, registered: &[workspace::Registration]) -> bool {
    if !b.project.starts_with(root)
        || !b.cwd.is_dir()
        || b.cwd.canonicalize().as_ref().ok() != Some(&b.cwd)
        || directory::project(&b.cwd).as_ref() != Some(&b.project)
    {
        return false;
    }
    // A nested workspace or a stale binding shadows its parent. Even an
    // unreadable or dangling marker cannot grant access through the parent.
    b.cwd.ancestors().take_while(|p| *p != root).all(|p| {
        !registered.iter().any(|row| row.path == p)
            && p.join(".git/th/workspace.json")
                .symlink_metadata()
                .is_err_and(|e| {
                    matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    )
                })
    })
}

fn check_scope(w: &Workspace, b: &Binding) -> Result<()> {
    let roots = workspace::registrations(&workspace::config()?)?;
    if !roots
        .iter()
        .any(|r| r.path == w.root && r.local_id == w.binding.local_id)
        || !project_matches(b, &w.root, &roots)
    {
        return Err(denied());
    }
    Ok(())
}

pub(crate) fn validate_reader(w: &Workspace, revision: &str) -> Result<()> {
    check_scope(w, reader(&Registry::load()?, revision)?)
}

pub(super) fn read(args: &Value) -> Result<Value> {
    let op = match args["action"].as_str() {
        Some("status") => "job.status",
        Some("result") => "job.result",
        _ => return Err(denied()),
    };
    let id = args["job_id"].as_str().ok_or_else(denied)?;
    let b = claude::metadata::caller()?;
    let proof = claude::inbox::check_tool(&b, "job", args, None)?;
    if proof.peer_request.is_some() || proof.direct.as_ref().is_none_or(|d| d.body.is_none()) {
        return Err(denied());
    }
    let w = workspace::find(None)?.ok_or_else(denied)?;
    let reg = Registry::load()?;
    let revision = &reg.caller(&b)?.profile.revision;
    if reader(&reg, revision)? != &b {
        return Err(denied());
    }
    check_scope(&w, &b)?;
    let receipt = crate::job::peer_read(op, id, &w, revision)?;

    // Receipt inspection may wait on an admission lock. Check the native
    // prompt and the registration again before releasing any field.
    if claude::metadata::caller()? != b {
        return Err(denied());
    }
    claude::inbox::check_tool(&b, "job", args, Some(&proof))?;
    let _checkout = w.read_locked()?;
    check_scope(&w, &b)?;
    if reader(&Registry::load()?, revision)? != &b
        || receipt["expires_at"]
            .as_u64()
            .is_none_or(|expiry| expiry <= now())
    {
        return Err(denied());
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        claude::metadata::Desktop,
        endpoint::Host,
        store::{self, uuid},
    };
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    fn binding(project: &Path) -> Binding {
        Binding {
            host: Host::Claude(Desktop {
                code: 400,
                mcp: 401,
                app: 398,
                host_session: format!("local_{}", uuid()),
                proc_start: "first".into(),
                processes: [1; 32],
                socket_dev: 3,
                socket_ino: 8,
            }),
            cwd: project.join("src"),
            project: project.to_owned(),
            account: "private-account".into(),
            thread: uuid(),
        }
    }

    #[test]
    fn only_one_current_local_code_revision_can_read() {
        let id = uuid();
        let b = binding(Path::new("/private/checkout"));
        let device = uuid();
        let mut reg: Registry = serde_json::from_value(json!({
            "format":store::FORMAT, "device":device, "retired":[], "removals":[],
            "peers":[{"profile":{"account_id":"local", "device_id":device, "peer_id":uuid(),
                "revision":id, "name":"local", "charter":"Review", "project":"checkout"},
                "binding":b,"doing":null,"updated":0,"teams":[]}]
        }))
        .unwrap();
        assert_eq!(reader(&reg, &id).unwrap(), &b);
        assert!(reader(&reg, &uuid()).is_err());
        reg.peers.push(reg.peers[0].clone());
        assert!(reader(&reg, &id).is_err());
        reg.peers.pop();
        let old = reg.peers[0].clone();
        reg.peers[0].profile.account_id = "team".into();
        assert!(reader(&reg, &id).is_err());
        reg.peers[0] = old.clone();
        reg.peers[0].profile.device_id = uuid();
        assert!(reader(&reg, &id).is_err());
        reg.peers[0] = old.clone();
        reg.peers[0].binding.host = Host::Codex;
        assert!(reader(&reg, &id).is_err());
        reg.peers[0] = old;
        reg.peers[0].profile.revision = uuid();
        assert!(reader(&reg, &id).is_err());
        reg.peers.clear();
        assert!(reader(&reg, &id).is_err());
    }

    #[test]
    fn nested_workspaces_and_aliases_cannot_inherit_a_parent_grant() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("nested/repo");
        let b = binding(&project);
        fs::create_dir_all(&b.cwd).unwrap();
        fs::create_dir_all(project.join(".git")).unwrap();
        assert!(project_matches(&b, &root, &[]));
        assert!(!project_matches(&b, &root.join("sibling"), &[]));
        let registration = workspace::Registration {
            local_id: uuid(),
            path: root.join("nested"),
            mode: "personal".into(),
            team: None,
            connection_id: None,
        };
        assert!(!project_matches(&b, &root, &[registration]));
        let mut alias = b.clone();
        alias.cwd = project.join("alias");
        symlink(&b.cwd, &alias.cwd).unwrap();
        assert!(!project_matches(&alias, &root, &[]));
        let sub = root.join("nested/.git/th");
        fs::create_dir_all(&sub).unwrap();
        symlink(sub.join("missing"), sub.join("workspace.json")).unwrap();
        assert!(!project_matches(&b, &root, &[]));
    }
}
