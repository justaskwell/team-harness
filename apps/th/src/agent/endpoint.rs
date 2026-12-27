//! An admitted destination carries exactly one host proof. An observation
//! or a process ancestry hint cannot be turned into a binding.
use super::{
    claude, gemini,
    host::{self, Delivery, Journal},
    store::{Attempt, Binding, denied, lock, parse},
};
use crate::Result;
use serde::{Deserialize, Serialize};
use std::fs::File;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Host {
    Codex,
    Gemini(gemini::Desktop),
    Claude(claude::metadata::Desktop),
}

impl Binding {
    pub fn same_host(&self, other: &Self) -> bool {
        std::mem::discriminant(&self.host) == std::mem::discriminant(&other.host)
    }

    // Threads in different native namespaces can have the same UUID.
    pub fn same_conversation(&self, other: &Self) -> bool {
        self.same_host(other) && self.thread == other.thread
    }

    pub fn lock_destination(&self) -> Result<File> {
        let host = match self.host {
            Host::Codex => "codex",
            Host::Claude(_) => "claude",
            Host::Gemini(_) => "gemini",
        };
        lock(&format!("destination-{host}-{}", parse(&self.thread)?))
    }

    pub fn worker_key(&self) -> &str {
        match self.host {
            Host::Codex => &self.thread,
            Host::Gemini(_) => "gemini-window",
            Host::Claude(ref c) => &c.host_session,
        }
    }

    pub fn uses_window(&self) -> bool {
        matches!(self.host, Host::Gemini(_))
    }

    pub fn requires_live_turn(&self) -> bool {
        !matches!(self.host, Host::Codex)
    }

    pub fn accepts_team(&self) -> bool {
        matches!(self.host, Host::Codex)
    }

    pub fn accepts_turn(&self, attempt: &Attempt) -> bool {
        match self.host {
            Host::Codex => true,
            Host::Gemini(_) | Host::Claude(_) => {
                attempt.stage == "running" && attempt.error.is_none()
            }
        }
    }

    pub fn preflight(&self, sender: &Self, team: bool) -> Result<()> {
        if team && (!self.accepts_team() || !sender.accepts_team()) {
            return Err(denied());
        }
        // A foreign terminal may have no Codex installation or account
        // access. A project MCP server has no Gemini UI permission either.
        // Queue against the exact registration. The daemon checks the live
        // destination in its own environment before submitting any notice.
        if matches!(
            (&sender.host, &self.host),
            (Host::Gemini(_) | Host::Claude(_), Host::Codex) | (Host::Claude(_), Host::Gemini(_))
        ) {
            return Ok(());
        }
        match self.host {
            Host::Codex => {
                let actual = host::verify(&self.thread)?;
                if actual.account != self.account || actual.cwd != self.cwd {
                    return Err(denied());
                }
                Ok(())
            }
            Host::Claude(_) => claude::metadata::verify(self).map(|_| ()),
            // A busy window permits saving. Submission still requires the
            // worker's fresh account check and a single-use permit.
            Host::Gemini(_) => match gemini::verify(self) {
                Err(e) if matches!(e.code.as_str(), "AGENT_HOST_PAUSED" | "BUSY") => Ok(()),
                result => result,
            },
        }
    }

    pub fn deliver(
        &self,
        body: &str,
        attempt: &Attempt,
        job: &impl Journal,
        history_only: bool,
    ) -> Result<()> {
        let delivery = Delivery {
            thread: &self.thread,
            cwd: &self.cwd,
            account: &self.account,
            attempt: &attempt.id,
            body,
            submitted: attempt.submitted,
        };
        match self.host {
            Host::Codex if history_only => host::check_receipt(&delivery, job),
            Host::Codex => host::deliver(delivery, job),
            Host::Claude(_) => claude::inbox::deliver(self, &delivery, job, history_only),
            Host::Gemini(_) => gemini::deliver(self, &delivery, job, history_only),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn address(host: &Value) -> Value {
        json!({"thread":"13c7411d-10fd-4541-9941-5b24eaf5bd2a", "cwd":"/work", "project":"/work",
            "account":"synthetic", "host":host})
    }
    fn gemini(id: u32) -> Value {
        json!({"gemini":{"project":"13c7411d-10fd-4541-9941-5b24eaf5bd2b",
            "pid":id, "helper":99, "trajectory":vec![1u8;32]}})
    }
    #[test]
    fn a_binding_requires_one_explicit_supported_host() {
        let mut untyped = address(&Value::Null);
        untyped.as_object_mut().unwrap().remove("host");
        assert!(serde_json::from_value::<Binding>(untyped.clone()).is_err());
        untyped["gemini"] = gemini(10)["gemini"].clone();
        assert!(serde_json::from_value::<Binding>(untyped).is_err());
        for host in [
            Value::Null,
            json!("claude"),
            json!({"gemini":null}),
            json!({"codex":null,"gemini":{}}),
        ] {
            assert!(serde_json::from_value::<Binding>(address(&host)).is_err());
        }
        for host in [json!("codex"), gemini(10)] {
            let original = address(&host);
            let verified: Binding = serde_json::from_value(original.clone()).unwrap();
            assert_eq!(serde_json::to_value(verified).unwrap(), original);
        }
    }

    #[test]
    fn claude_mcp_can_queue_locally_without_opening_other_desktops() {
        let sender: Binding = serde_json::from_value(address(&json!({"claude":{
            "code":11, "mcp":12, "desktop":13, "host_session":"synthetic",
            "proc_start":"synthetic", "processes":vec![0;32], "socket_dev":1, "socket_ino":2
        }})))
        .unwrap();
        for host in [gemini(10), json!("codex")] {
            let target: Binding = serde_json::from_value(address(&host)).unwrap();
            target.preflight(&sender, false).unwrap();
            assert_eq!(
                target.preflight(&sender, true).unwrap_err().code,
                "AGENT_ACCESS_REQUIRED"
            );
            assert!(!target.same_conversation(&sender));
        }
    }

    #[test]
    fn gemini_sender_queues_for_codex_without_access_to_its_executable_or_profile() {
        let sender: Binding = serde_json::from_value(address(&gemini(10))).unwrap();
        let target: Binding = serde_json::from_value(address(&json!("codex"))).unwrap();
        assert!(!target.same_conversation(&sender));
        target.preflight(&sender, false).unwrap();
        assert_eq!(
            target.preflight(&sender, true).unwrap_err().code,
            "AGENT_ACCESS_REQUIRED"
        );
    }

    #[test]
    fn a_thread_id_is_scoped_to_its_host_and_does_not_prove_the_destination() {
        let codex: Binding = serde_json::from_value(address(&json!("codex"))).unwrap();
        let desktop: Binding = serde_json::from_value(address(&gemini(10))).unwrap();
        let relaunched: Binding = serde_json::from_value(address(&gemini(20))).unwrap();
        assert!(!desktop.same_host(&codex));
        assert!(!desktop.same_conversation(&codex));
        assert_ne!(desktop.worker_key(), codex.worker_key());
        assert!(desktop.same_conversation(&relaunched));
        assert_ne!(desktop, relaunched);
        assert!(codex.accepts_team());
        assert!(!desktop.accepts_team());
        assert_eq!(
            desktop.preflight(&codex, true).unwrap_err().code,
            "AGENT_ACCESS_REQUIRED"
        );
        let mut a = Attempt::new();
        assert!(!desktop.accepts_turn(&a));
        a.stage = "running".into();
        a.submitted = true;
        assert!(desktop.accepts_turn(&a));
        a.error = Some("AGENT_HOST_STOPPED".into());
        assert!(!desktop.accepts_turn(&a));
    }
}
