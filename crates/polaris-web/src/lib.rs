//! Polaris web UI — Slint compiled to wasm32 for the browser.
//!
//! No runtime: this is a UI demo. All in-process state is mocked so the
//! UI renders identically to the desktop version. Backend integration
//! (LLM calls, sandbox, store) requires a separate `polaris-server`
//! that this client would talk to over WebSocket — out of scope here.

#![cfg(target_arch = "wasm32")]

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use wasm_bindgen::prelude::*;

slint::include_modules!();

#[wasm_bindgen(start)]
pub fn main() -> Result<(), slint::PlatformError> {
    console_error_panic_hook::set_once();

    let ui = MainWindow::new()?;

    // Seed the form with a friendly placeholder so the demo isn't blank.
    ui.set_workspace_path(SharedString::from("/path/to/repo"));

    // Demo data — purely cosmetic, no backend wired up.
    seed_demo_data(&ui);

    // Stub callbacks so clicks don't panic.
    let weak = ui.as_weak();
    ui.on_start_task(move || {
        if let Some(w) = weak.upgrade() {
            w.set_error_banner(SharedString::from(
                "This is the web preview. Backend isn't connected — run the desktop app for live tasks.",
            ));
        }
    });
    ui.on_stop_task(|| {});
    ui.on_pick_workspace(|| {});
    ui.on_give_feedback(|_| {});
    ui.on_open_task(|_| {});
    ui.on_prefill_from_task(|_| {});
    ui.on_open_event(|_| {});
    let weak = ui.as_weak();
    ui.on_close_event_detail(move || {
        if let Some(w) = weak.upgrade() {
            w.set_event_detail_open(false);
        }
    });
    ui.on_select_provider(|_| {});
    ui.on_new_provider(|| {});
    ui.on_save_provider(|| {});
    ui.on_delete_provider(|| {});
    ui.on_save_app_settings(|| {});
    ui.on_pick_default_workspace(|| {});

    ui.run()
}

fn seed_demo_data(ui: &MainWindow) {
    // History
    let history = VecModel::from(vec![
        TaskHistoryRow {
            id: "demo-1".into(),
            short_id: "7c3e8d2".into(),
            status: "running".into(),
            goal: "Fix login bug in src/auth/login.py".into(),
            branch: "polaris/7c3e8d2".into(),
        },
        TaskHistoryRow {
            id: "demo-2".into(),
            short_id: "3a91f44".into(),
            status: "succeeded".into(),
            goal: "Add /users pagination endpoint".into(),
            branch: "polaris/3a91f44".into(),
        },
        TaskHistoryRow {
            id: "demo-3".into(),
            short_id: "c401b8e".into(),
            status: "failed".into(),
            goal: "Refactor auth middleware".into(),
            branch: "polaris/c401b8e".into(),
        },
    ]);
    ui.set_history(ModelRc::new(history));

    // Status card
    ui.set_status(StatusCard {
        task_id: "7c3e8d2-…-c1b9".into(),
        status: "running".into(),
        branch: "polaris/7c3e8d2".into(),
        steps: 12,
        tokens_used: 4823,
        seconds: 47,
        pct_used: 12,
        qa_line: "".into(),
        final_sha: "".into(),
    });

    // Decisions
    let decisions = VecModel::from(vec![
        DecisionRow {
            applies_at: 6,
            deviation: "none".into(),
            level: "allow".into(),
            rationale: "On track — locating the bug before patching.".into(),
            instruction: "".into(),
            confidence: 0.9,
        },
        DecisionRow {
            applies_at: 8,
            deviation: "slight".into(),
            level: "remind".into(),
            rationale: "Trying a refactor when the goal is to fix.".into(),
            instruction: "Stop refactoring auth, locate the bug.".into(),
            confidence: 0.6,
        },
    ]);
    ui.set_decisions(ModelRc::new(decisions));

    // Telemetry
    let events = VecModel::from(vec![
        EventRow {
            seq: 1,
            timestamp: "10:14:02".into(),
            kind: "tool".into(),
            summary: "read src/auth/login.py".into(),
            intent: "Inspect current implementation.".into(),
        },
        EventRow {
            seq: 2,
            timestamp: "10:14:08".into(),
            kind: "tool".into(),
            summary: "edit src/auth/login.py".into(),
            intent: "Patch the off-by-one in token validation.".into(),
        },
        EventRow {
            seq: 3,
            timestamp: "10:14:21".into(),
            kind: "tool".into(),
            summary: "run `cargo test` ⚠ E0432".into(),
            intent: "Run the test suite.".into(),
        },
        EventRow {
            seq: 4,
            timestamp: "10:14:25".into(),
            kind: "anomaly".into(),
            summary: "loop: same error repeated 3+ times: E0432".into(),
            intent: "".into(),
        },
        EventRow {
            seq: 5,
            timestamp: "10:14:31".into(),
            kind: "report".into(),
            summary: "Inspecting imports | unsure why E0432 fires".into(),
            intent: "".into(),
        },
        EventRow {
            seq: 6,
            timestamp: "10:14:42".into(),
            kind: "checkpoint".into(),
            summary: "checkpoint at step 6".into(),
            intent: "".into(),
        },
    ]);
    ui.set_events(ModelRc::new(events));

    // Providers (so the Providers tab isn't empty in the demo)
    let providers = VecModel::from(vec![ProviderRow {
        id: "demo".into(),
        name: "Demo provider".into(),
        protocol: "anthropic".into(),
        endpoint: "".into(),
        default_model: "claude-sonnet-4-6".into(),
        has_key: true,
    }]);
    ui.set_providers(ModelRc::new(providers));
    ui.set_provider_id_list(ModelRc::new(VecModel::from(vec![SharedString::from("demo")])));
}
