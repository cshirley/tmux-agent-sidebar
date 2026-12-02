use crate::tmux;

use super::super::context::{append_subagent, drain_pending_teardowns, remove_subagent};
use serde_json::Value;

fn sanitize_subagent_type(raw: &str) -> String {
    raw.replace(',', " ").trim().to_string()
}

/// Pi extension sends the full desired tree in one hook (avoids lost-update
/// races and supports `tasks[]` / concurrent tool calls).
pub(in crate::cli::hook) fn on_subagent_sync(pane: &str, input: &Value) -> i32 {
    let entries = input
        .get("entries")
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice());
    let Some(entries) = entries else {
        return 0;
    };
    with_pane_subagents_lock(pane, || {
        let mut parts: Vec<String> = Vec::new();
        for entry in entries {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let ty = obj
                .get("agent_type")
                .and_then(|v| v.as_str())
                .map(sanitize_subagent_type)
                .filter(|s| !s.is_empty());
            let id = obj
                .get("agent_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let (Some(ty), Some(id)) = (ty, id) {
                parts.push(format!("{}:{}", ty, id));
            }
        }
        if parts.is_empty() {
            tmux::unset_pane_option(pane, tmux::PANE_SUBAGENTS);
        } else {
            tmux::set_pane_option(pane, tmux::PANE_SUBAGENTS, &parts.join(","));
        }
    });
    0
}

/// Serialize read-modify-write on `@pane_subagents`. Pi / dev harness can fire
/// several `subagent-start` hooks at once (parallel Task/subagent tools); without
/// a lock, each hook reads the same pre-append list and the last writer wins.
fn with_pane_subagents_lock<R>(pane: &str, f: impl FnOnce() -> R) -> R {
    #[cfg(unix)]
    {
        use std::fs::OpenOptions;
        use std::os::unix::io::AsRawFd;

        let encoded = pane.replace('%', "_");
        let lock_path = format!("/tmp/tmux-agent-sidebar-subagents{}.lock", encoded);
        // Degrade to an unlocked update rather than crashing the hook when
        // the lock file cannot be opened (e.g. read-only /tmp).
        let Ok(file) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
        else {
            return f();
        };
        let fd = file.as_raw_fd();
        // SAFETY: flock on a dedicated lock file; LOCK_EX/UN paired on same fd.
        unsafe {
            libc::flock(fd, libc::LOCK_EX);
        }
        let result = f();
        unsafe {
            libc::flock(fd, libc::LOCK_UN);
        }
        result
    }
    #[cfg(not(unix))]
    {
        f()
    }
}

pub(in crate::cli::hook) fn on_subagent_start(
    pane: &str,
    agent_type: &str,
    agent_id: Option<&str>,
) -> i32 {
    // Claude Code always sends agent_id per the hooks spec; drop the
    // event silently if it's missing so the tree never gains an
    // untrackable entry.
    let Some(id) = agent_id.filter(|s| !s.is_empty()) else {
        return 0;
    };
    with_pane_subagents_lock(pane, || {
        let current = tmux::get_pane_option_value(pane, tmux::PANE_SUBAGENTS);
        let new_val = append_subagent(&current, agent_type, id);
        tmux::set_pane_option(pane, tmux::PANE_SUBAGENTS, &new_val);
    });
    0
}

pub(in crate::cli::hook) fn on_subagent_stop(pane: &str, agent_id: Option<&str>) -> i32 {
    let Some(id) = agent_id.filter(|s| !s.is_empty()) else {
        return 0;
    };
    let drained_to_empty = with_pane_subagents_lock(pane, || {
        let current = tmux::get_pane_option_value(pane, tmux::PANE_SUBAGENTS);
        match remove_subagent(&current, id) {
            None => false,
            Some(new_val) if new_val.is_empty() => {
                tmux::unset_pane_option(pane, tmux::PANE_SUBAGENTS);
                true
            }
            Some(new_val) => {
                tmux::set_pane_option(pane, tmux::PANE_SUBAGENTS, &new_val);
                false
            }
        }
    });
    // Once the last subagent stops, replay any teardown that was deferred
    // because subagents were active when SessionEnd / WorktreeRemove fired.
    if drained_to_empty {
        drain_pending_teardowns(pane);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::super::session::on_session_end;
    use super::super::worktree::on_worktree_remove;
    use super::*;
    use crate::cli::hook::context::{PENDING_SESSION_END, PENDING_WORKTREE_REMOVE};
    use crate::desktop_notification;
    use std::fs;

    fn default_notifications() -> desktop_notification::DesktopNotificationSettings {
        desktop_notification::DesktopNotificationSettings {
            enabled: false,
            events: Default::default(),
        }
    }

    #[test]
    fn on_subagent_sync_replaces_full_list() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_SYNC";
        use serde_json::json;
        on_subagent_sync(
            pane,
            &json!({
                "entries": [
                    {"agent_type": "review-code", "agent_id": "call-1:0"},
                    {"agent_type": "review-security", "agent_id": "call-1:1"},
                ]
            }),
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some("review-code:call-1:0,review-security:call-1:1")
        );
        on_subagent_sync(
            pane,
            &json!({"entries": [{"agent_type": "review-code", "agent_id": "call-1:0"}]}),
        );
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some("review-code:call-1:0")
        );
        on_subagent_sync(pane, &json!({"entries": []}));
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
    }

    #[test]
    fn on_subagent_start_appends_to_list() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_START";
        on_subagent_start(pane, "Explore", Some("sub-1"));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some("Explore:sub-1")
        );
        on_subagent_start(pane, "Plan", Some("sub-2"));
        assert_eq!(
            tmux::test_mock::get(pane, tmux::PANE_SUBAGENTS).as_deref(),
            Some("Explore:sub-1,Plan:sub-2")
        );
    }

    #[test]
    fn on_subagent_start_drops_event_without_id() {
        let _guard = tmux::test_mock::install();
        let pane = "%SUB_NO_ID";
        on_subagent_start(pane, "Explore", None);
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
        on_subagent_start(pane, "Explore", Some(""));
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_SUBAGENTS));
    }

    // ─── deferred teardown regression tests ─────────────────────────
    //
    // These pin the invariant that WorktreeRemove fired while subagents
    // are active must not be lost forever — it is recorded as a pending
    // marker and replayed by `on_subagent_stop` once the subagent list
    // drains to empty.
    //
    // SessionEnd does NOT participate in the deferred-drain dance: we
    // can't tell a parent SessionEnd from a child's, and letting the
    // drain replay one on the wrong side risks wiping a live parent.

    #[test]
    fn session_end_while_subagents_active_is_a_no_op() {
        // Regression: previously `on_session_end` set PENDING_SESSION_END
        // whenever `@pane_subagents` was non-empty, and the next
        // `on_subagent_stop` would turn that marker into
        // `run_session_end_teardown`. Because subagents share the
        // parent's `$TMUX_PANE`, there is no way to guarantee the
        // SessionEnd came from the parent — so the safer default is to
        // skip the event entirely and leave the parent's state alone.
        let _guard = tmux::test_mock::install();
        let pane = "%CHILD_SESSIONEND";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_AGENT, "claude");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/repo/parent");
        tmux::test_mock::set(pane, tmux::PANE_STATUS, "running");
        let log_path = crate::activity::log_file_path(pane);
        let _ = fs::create_dir_all(log_path.parent().unwrap());
        fs::write(&log_path, "1234567890|Read|main.rs\n").unwrap();

        on_session_end(pane, "claude", "", &default_notifications());
        assert!(
            !tmux::test_mock::contains(pane, PENDING_SESSION_END),
            "child SessionEnd must not record a pending teardown"
        );
        // Every parent field must survive.
        assert!(tmux::test_mock::contains(pane, tmux::PANE_AGENT));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_CWD));
        assert!(tmux::test_mock::contains(pane, tmux::PANE_STATUS));
        assert!(log_path.exists());

        // Subsequent subagent stop must not trigger a teardown either.
        on_subagent_stop(pane, Some("sub-1"));
        assert!(
            tmux::test_mock::contains(pane, tmux::PANE_AGENT),
            "SubagentStop draining an empty list must not tear down a live parent"
        );
        assert!(log_path.exists());

        fs::remove_file(&log_path).ok();
    }

    #[test]
    fn pending_worktree_remove_drains_when_last_subagent_stops() {
        let _guard = tmux::test_mock::install();
        let pane = "%PARENT_WT_DEFER";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1");
        tmux::test_mock::set(pane, tmux::PANE_WORKTREE_NAME, "feat");
        tmux::test_mock::set(pane, tmux::PANE_WORKTREE_BRANCH, "feat");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/wt/feat");

        on_worktree_remove(pane);
        assert!(
            tmux::test_mock::contains(pane, PENDING_WORKTREE_REMOVE),
            "WorktreeRemove must be deferred via the pending marker"
        );
        assert!(tmux::test_mock::contains(pane, tmux::PANE_WORKTREE_NAME));

        on_subagent_stop(pane, Some("sub-1"));

        assert!(!tmux::test_mock::contains(pane, tmux::PANE_WORKTREE_NAME));
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_WORKTREE_BRANCH));
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_CWD));
        assert!(
            !tmux::test_mock::contains(pane, PENDING_WORKTREE_REMOVE),
            "pending marker must be cleared once teardown runs"
        );
    }

    #[test]
    fn pending_worktree_remove_waits_for_last_subagent() {
        // Equivalent of the old `pending_teardown_does_not_fire_until_subagents_empty`
        // but anchored on WorktreeRemove, which still uses the deferred
        // drain (SessionEnd dropped it intentionally — see the comment
        // above `session_end_while_subagents_active_is_a_no_op`).
        let _guard = tmux::test_mock::install();
        let pane = "%PARENT_WT_PARTIAL";
        tmux::test_mock::set(pane, tmux::PANE_SUBAGENTS, "Explore:sub-1,Plan:sub-2");
        tmux::test_mock::set(pane, tmux::PANE_WORKTREE_NAME, "feat");
        tmux::test_mock::set(pane, tmux::PANE_WORKTREE_BRANCH, "feat");
        tmux::test_mock::set(pane, tmux::PANE_CWD, "/wt/feat");

        on_worktree_remove(pane);
        assert!(tmux::test_mock::contains(pane, PENDING_WORKTREE_REMOVE));

        // First child stops — list still has sub-2, teardown must NOT fire.
        on_subagent_stop(pane, Some("sub-1"));
        assert!(
            tmux::test_mock::contains(pane, tmux::PANE_WORKTREE_NAME),
            "teardown must wait for the LAST subagent"
        );
        assert!(tmux::test_mock::contains(pane, PENDING_WORKTREE_REMOVE));

        // Last child stops — now teardown fires.
        on_subagent_stop(pane, Some("sub-2"));
        assert!(!tmux::test_mock::contains(pane, tmux::PANE_WORKTREE_NAME));
        assert!(!tmux::test_mock::contains(pane, PENDING_WORKTREE_REMOVE));
    }
}
