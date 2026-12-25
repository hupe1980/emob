//! An agent's manifest grants three tools in one shape and nothing else
//! (spec 064, SR-462, SR-466). `csmsd` at start and `cargo xtask check` both
//! call the loader these cases go through.

use std::path::{Path, PathBuf};

use csmsd::agent::manifest::{load, load_all};

const EXAMPLE: &str = include_str!("../../../deploy/agents/support.yaml");

fn written(dir: &tempfile::TempDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    path
}

/// The example with `from` replaced by `to`; the replacement must take.
fn edited(from: &str, to: &str) -> String {
    assert!(EXAMPLE.contains(from), "the example has no {from:?}");
    EXAMPLE.replace(from, to)
}

fn refusal(agent: &str, text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = written(&dir, "manifest.yaml", text);
    let reason = load(agent, &path).expect_err("the manifest is refused");
    assert!(reason.contains("manifest.yaml"), "names the file: {reason}");
    reason
}

#[test]
fn the_example_manifest_grants_the_three_tools() {
    let dir = tempfile::tempdir().unwrap();
    let path = written(&dir, "support.yaml", EXAMPLE);
    let loaded = load("support", &path).unwrap();
    let granted: Vec<&str> = loaded
        .manifest
        .spec
        .tools
        .iter()
        .map(|grant| grant.reference.as_str())
        .collect();
    assert_eq!(
        granted,
        [
            "tool://csmsd/reset",
            "tool://csmsd/unlock_connector",
            "tool://csmsd/trigger_message"
        ]
    );
}

// 064-the-estate-among-others/SR-462
#[test]
fn sr_462_a_manifest_with_a_remote_start_is_refused_naming_the_tool() {
    let reason = refusal(
        "support",
        &edited("tool://csmsd/reset", "tool://csmsd/remote_start"),
    );
    assert!(reason.contains("tool://csmsd/remote_start"), "{reason}");
}

// 064-the-estate-among-others/SR-462
#[test]
fn sr_462_an_unreadable_or_malformed_manifest_is_refused_naming_the_file() {
    let reason = load("support", Path::new("/nonexistent/support.yaml")).unwrap_err();
    assert!(reason.contains("/nonexistent/support.yaml"), "{reason}");
    refusal("support", "kind: Agent\nmetadata: [");
}

// 064-the-estate-among-others/SR-462
#[test]
fn sr_462_a_read_only_grant_is_refused() {
    let text = EXAMPLE.replacen("mutates: true", "mutates: false", 1);
    let reason = refusal("support", &text);
    assert!(
        reason.contains("reset") && reason.contains("mutates"),
        "{reason}"
    );
}

// 064-the-estate-among-others/SR-462
#[test]
fn sr_462_a_grant_without_its_protected_fields_is_refused() {
    let reason = refusal(
        "support",
        &edited(
            "one_of: [StatusNotification, Heartbeat, MeterValues, BootNotification]",
            "one_of: [StatusNotification, FirmwareStatusNotification]",
        ),
    );
    assert!(reason.contains("trigger_message"), "{reason}");
    let reason = refusal(
        "support",
        &edited(
            "allowed_sources: [\"peer:agent:support\"]",
            "allowed_sources: [\"model.complete\"]",
        ),
    );
    assert!(reason.contains("protected fields"), "{reason}");
}

// 064-the-estate-among-others/SR-462
#[test]
fn sr_462_a_manifest_with_a_model_or_an_execution_is_refused() {
    let reason = refusal(
        "support",
        &edited(
            "spec:\n",
            "spec:\n  models: { privileged: { provider: fake, model: m-1 } }\n",
        ),
    );
    assert!(reason.contains("spec.models"), "{reason}");
    let reason = refusal(
        "support",
        &edited(
            "spec:\n",
            "spec:\n  execution: { kind: completion }\n  models: { privileged: { provider: fake, model: m-1 } }\n",
        ),
    );
    assert!(reason.contains("spec.execution"), "{reason}");
}

// 064-the-estate-among-others/SR-466
#[test]
fn sr_466_another_agents_name_or_capability_is_refused() {
    let reason = refusal("field", EXAMPLE);
    assert!(reason.contains("metadata.name"), "{reason}");
    let reason = refusal(
        "support",
        &edited("station.act.support", "station.act.field"),
    );
    assert!(reason.contains("station.act.support"), "{reason}");
}

// 064-the-estate-among-others/SR-466
#[test]
fn sr_466_two_agents_with_one_manifest_are_refused_naming_both() {
    let dir = tempfile::tempdir().unwrap();
    let path = written(&dir, "support.yaml", EXAMPLE);
    let reason = load_all([("support", path.as_path()), ("field", path.as_path())]).unwrap_err();
    assert!(
        reason.contains("support") && reason.contains("field"),
        "{reason}"
    );

    let other = written(&dir, "field.yaml", &EXAMPLE.replace("support", "field"));
    let loaded = load_all([("support", path.as_path()), ("field", other.as_path())]).unwrap();
    assert_eq!(loaded.len(), 2);
    assert_ne!(loaded[0].file, loaded[1].file);
}
