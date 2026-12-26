//! An admitted destination carries exactly one host proof. An observation
//! or a process ancestry hint cannot be turned into a binding.
use super::{
    gemini,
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
            Host::Gemini(_) => "gemini",
        };
        lock(&format!("destination-{host}-{}", parse(&self.thread)?))
    }

    pub fn worker_key(&self) -> &str {
        match self.host {
            Host::Codex => &self.thread,
            Host::Gemini(_) => "gemini-window",
        }
    }

    pub fn uses_window(&self) -> bool {
        matches!(self.host, Host::Gemini(_))
    }

    pub fn accepts_team(&self) -> bool {
        matches!(self.host, Host::Codex)
    }

    pub fn accepts_turn(&self, attempt: &Attempt) -> bool {
        match self.host {
            Host::Codex => true,
            Host::Gemini(_) => attempt.stage == "running" && attempt.error.is_none(),
        }
    }

    pub fn preflight(&self, team: bool) -> Result<()> {
        if team && !self.accepts_team() {
            return Err(denied());
        }
        match self.host {
            Host::Codex => {
                let actual = host::verify(&self.thread)?;
                if actual.account != self.account || actual.cwd != self.cwd {
                    return Err(denied());
                }
                Ok(())
            }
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
            desktop.preflight(true).unwrap_err().code,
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
