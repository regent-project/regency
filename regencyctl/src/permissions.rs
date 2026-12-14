//! RabbitMQ permissions per service (D4, D7, D10, D11, D13, D24 tables), as the
//! (configure, write, read) regular expressions of the management API.
//!
//! Every service declares the exchanges it uses (configure on them);
//! binding a queue needs write on the queue and read on the exchange;
//! publishing needs write on the exchange; consuming needs read on the queue.

const EXCHANGES: &str =
    r"regency\.(tasks|reports|lifecycle|commands|dead|status|agents|agents\.replies)";
/// Every service publishes its instance status (D21).
const STATUS: &str = r"regency\.status";
const DEAD: &str = r"regency\.dead(\.parked)?";

pub struct Permissions {
    pub configure: String,
    pub write: String,
    pub read: String,
}

fn any(parts: &[&str]) -> String {
    if parts.is_empty() {
        "^$".to_string()
    } else {
        format!("^({})$", parts.join("|"))
    }
}

/// `None` for an unknown service.
pub fn for_service(service: &str) -> Option<Permissions> {
    let p = |c: &[&str], w: &[&str], r: &[&str]| Permissions {
        configure: any(c),
        write: any(w),
        read: any(r),
    };
    Some(match service {
        "scheduler" => p(
            &[
                EXCHANGES,
                r"regency\.tasks\..+",
                r"regency\.commands\.scheduler",
                DEAD,
                r"scheduler\..+",
            ],
            &[
                STATUS,
                r"regency\.(tasks|lifecycle)",
                r"regency\.tasks\..+",
                r"regency\.commands\.scheduler",
                DEAD,
                r"scheduler\..+",
            ],
            &[
                r"regency\.(tasks|commands|dead)",
                r"regency\.commands\.scheduler",
                r"scheduler\..+",
            ],
        ),
        "runner" => p(
            &[EXCHANGES, r"regency\.tasks\..+", DEAD, r"runner\..+"],
            &[
                STATUS,
                r"regency\.(reports|lifecycle|agents)",
                r"regency\.tasks\..+",
                DEAD,
                r"runner\..+",
                r"regency\.live",
            ],
            &[
                r"regency\.(tasks|dead|agents\.replies)",
                r"regency\.tasks\..+",
                r"regency\.control",
                r"runner\..+",
            ],
        ),
        // D51: its delivery queue, bound to its hosts on regency.agents
        "agent-gateway" => p(
            &[EXCHANGES, r"agent-gateway\..+"],
            &[
                STATUS,
                r"regency\.(reports|commands|agents\.replies)",
                r"regency\.live",
                r"agent-gateway\..+",
            ],
            &[r"regency\.agents", r"agent-gateway\..+"],
        ),
        "recorder" => p(
            &[
                EXCHANGES,
                r"regency\.(reports|lifecycle|commands|status)\.recorder",
                DEAD,
            ],
            &[
                STATUS,
                r"regency\.(reports|lifecycle|commands|status)\.recorder",
                DEAD,
            ],
            &[
                EXCHANGES,
                r"regency\.(reports|lifecycle|commands|status)\.recorder",
                r"regency\.dead",
            ],
        ),
        "api" => p(
            &[EXCHANGES],
            &[
                STATUS,
                r"regency\.(commands|lifecycle)",
                r"regency\.control",
                r"regency\.auth",
            ],
            &[r"regency\.live", r"regency\.auth"],
        ),
        "sourcesync" => p(
            &[EXCHANGES, r"amq\.gen-.+", r"sourcesync\..+"],
            &[
                STATUS,
                r"regency\.commands",
                r"amq\.gen-.+",
                r"sourcesync\..+",
            ],
            &[r"regency\.commands", r"amq\.gen-.+", r"sourcesync\..+"],
        ),
        // D38: shard locks and members queue only; it publishes nothing
        // but its status
        "notifier" => p(
            &[EXCHANGES, r"amq\.gen-.+", r"notifier\..+"],
            &[STATUS, r"amq\.gen-.+", r"notifier\..+"],
            &[r"amq\.gen-.+", r"notifier\..+"],
        ),
        _ => return None,
    })
}

/// CouchDB role of a service (`regencylib::databases`).
pub fn couch_role(service: &str) -> Option<&'static str> {
    use regencylib::databases::*;
    Some(match service {
        "recorder" => ROLE_RECORDER,
        "api" => ROLE_API,
        "scheduler" => ROLE_SCHEDULER,
        "agent-gateway" => ROLE_AGENT_GATEWAY,
        "sourcesync" => ROLE_SOURCESYNC,
        "notifier" => ROLE_NOTIFIER,
        "runner" => ROLE_RUNNER,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allows(pattern: &str, name: &str) -> bool {
        regex::Regex::new(pattern).unwrap().is_match(name)
    }

    #[test]
    fn least_privilege() {
        for service in [
            "scheduler",
            "runner",
            "agent-gateway",
            "recorder",
            "api",
            "sourcesync",
            "notifier",
        ] {
            assert!(for_service(service).is_some(), "{service}");
        }
        assert!(for_service("nope").is_none());
        let gateway = for_service("agent-gateway").unwrap();
        assert!(allows(&gateway.write, "regency.reports"));
        assert!(
            !allows(&gateway.write, "regency.tasks"),
            "a compromised agent gateway cannot publish tasks"
        );
        let runner = for_service("runner").unwrap();
        assert!(allows(&runner.read, "regency.tasks.default.assess"));
        assert!(allows(&runner.read, "regency.tasks.default.repl"));
        assert!(allows(&runner.read, "regency.control"));
        assert!(allows(&runner.configure, "runner.lock.default.256.part-3"));
        assert!(!allows(&runner.write, "regency.tasks"));
        // D51: runners send work to agents, the agent gateway answers
        assert!(allows(&runner.write, "regency.agents"));
        assert!(!allows(&runner.write, "regency.agents.replies"));
        assert!(allows(&runner.read, "regency.agents.replies"));
        assert!(allows(&gateway.write, "regency.agents.replies"));
        assert!(!allows(&gateway.write, "regency.agents"));
        assert!(allows(&gateway.read, "agent-gateway.gw-1"));
        assert!(allows(&gateway.configure, "agent-gateway.gw-1"));
        let scheduler = for_service("scheduler").unwrap();
        assert!(allows(&scheduler.write, "regency.tasks"));
        assert!(allows(&scheduler.configure, "scheduler.lock.256.shard-0"));
        assert!(!allows(&scheduler.write, "regency.reports"));
        let api = for_service("api").unwrap();
        assert!(allows(&api.write, "regency.control"));
        // D24: runners and the agent gateway publish live views, api reads them
        assert!(allows(&runner.write, "regency.live"));
        assert!(allows(&gateway.write, "regency.live"));
        assert!(allows(&api.read, "regency.live"));
        assert!(!allows(&api.write, "regency.live"));
        assert!(!allows(&gateway.read, "regency.live"));
        for service in [
            "scheduler",
            "runner",
            "agent-gateway",
            "recorder",
            "api",
            "sourcesync",
            "notifier",
        ] {
            let permissions = for_service(service).unwrap();
            assert!(allows(&permissions.write, "regency.status"), "{service}");
            assert!(
                allows(&permissions.configure, "regency.status"),
                "{service}"
            );
        }
        let notifier = for_service("notifier").unwrap();
        assert!(allows(&notifier.configure, "notifier.lock.64.shard-3"));
        assert!(!allows(&notifier.write, "regency.commands"));
        assert!(!allows(&notifier.write, "regency.tasks"));
        let recorder = for_service("recorder").unwrap();
        assert!(allows(&recorder.read, "regency.status.recorder"));
        assert!(!allows(&api.write, "regency.tasks"));
    }
}
