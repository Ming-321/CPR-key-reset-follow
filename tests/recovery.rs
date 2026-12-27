use gateway_plugin_sdk::{
    PluginFault,
    call::{
        data::{QuotaFacts, QuotaWindowFacts},
        key_budgets::{KeyBudget, KeyBudgetWindow, SetKeyBudgetWindowRequest, WindowPeriod},
    },
};
use key_reset_follow::{
    cycle::WEEK,
    engine::Engine,
    host::{Host, fault},
    model::{Pending, State},
};
use std::{collections::BTreeMap, sync::Mutex};
#[derive(Default)]
struct Storage {
    state: State,
    version: u64,
    alignments: Vec<String>,
    windows: BTreeMap<String, KeyBudgetWindow>,
    last: BTreeMap<String, SetKeyBudgetWindowRequest>,
    writes: Vec<SetKeyBudgetWindowRequest>,
    charges: Vec<(i64, u32)>,
    lose_release: bool,
    history_missing: bool,
    refreshes: usize,
    time: i64,
    reset_at: i64,
    fail_save_at: Option<u64>,
    lost_response: Option<String>,
    hang_set: bool,
    missing_window: bool,
    changed_window: bool,
    fail_budget: Option<String>,
    used_percent: f64,
}
struct Fake(Mutex<Storage>);
impl Fake {
    fn new() -> Self {
        Self(Mutex::new(Storage {
            time: 1000000,
            reset_at: WEEK,
            used_percent: 10.0,
            ..Default::default()
        }))
    }
}
impl Host for Fake {
    async fn load(&self) -> Result<(State, Option<u64>), PluginFault> {
        let s = self.0.lock().unwrap();
        Ok((s.state.clone(), (s.version > 0).then_some(s.version)))
    }
    async fn save(&self, state: &State, version: Option<u64>) -> Result<u64, PluginFault> {
        let mut s = self.0.lock().unwrap();
        if version.unwrap_or(0) != s.version || s.fail_save_at == Some(s.version + 1) {
            return Err(fault("injected state failure"));
        }
        s.version += 1;
        s.state = serde_json::from_slice(&serde_json::to_vec(state).unwrap()).unwrap();
        Ok(s.version)
    }
    async fn refresh(&self, account: &str) -> Result<QuotaFacts, PluginFault> {
        let mut s = self.0.lock().unwrap();
        s.refreshes += 1;
        Ok(QuotaFacts {
            schema_version: 1,
            account_id: account.into(),
            observed_at_ms: Some(s.time),
            windows: if s.missing_window {
                vec![]
            } else {
                vec![QuotaWindowFacts {
                    key: if s.changed_window {
                        "codex:604800s:secondary_window"
                    } else {
                        "codex:604800s"
                    }
                    .into(),
                    window_seconds: Some(604800),
                    used_percent: Some(s.used_percent),
                    reset_at_ms: Some(s.reset_at),
                }]
            },
        })
    }
    async fn budget(&self, key: &str) -> Result<KeyBudget, PluginFault> {
        if self.0.lock().unwrap().fail_budget.as_deref() == Some(key) {
            return Err(fault("budget unavailable"));
        }
        let w = self.window(key).await?;
        Ok(KeyBudget {
            client_key_id: key.into(),
            daily_limit_usd: "0".into(),
            weekly_limit_usd: "60".into(),
            daily_used_usd: "0".into(),
            weekly_used_usd: w.used_usd,
            daily_resets_at_ms: None,
            weekly_resets_at_ms: w.ends_at_us.map(|t| t / 1000),
        })
    }
    async fn reset(&self, _: &str) -> Result<(), PluginFault> {
        panic!("自动对齐不得调用清零")
    }
    async fn window(&self, key: &str) -> Result<KeyBudgetWindow, PluginFault> {
        let s = self.0.lock().unwrap();
        if s.fail_budget.as_deref() == Some(key) {
            return Err(fault("unavailable"));
        }
        Ok(s.windows.get(key).cloned().unwrap_or(KeyBudgetWindow {
            revision: 0,
            explicit: false,
            starts_at_us: None,
            ends_at_us: None,
            used_usd: "12".into(),
        }))
    }
    async fn write_window(&self, r: SetKeyBudgetWindowRequest) -> Result<u64, PluginFault> {
        assert_eq!(r.period, WindowPeriod::Weekly);
        let key = r.client_key_id.clone();
        let mut w = self.window(&key).await?;
        if self.0.lock().unwrap().hang_set {
            std::future::pending::<()>().await;
        }
        let mut s = self.0.lock().unwrap();
        if w.revision == r.expected_revision + 1 && s.last.get(&key) == Some(&r) {
            return Ok(w.revision);
        }
        if w.revision != r.expected_revision || (s.history_missing && r.window.is_some()) {
            return Err(PluginFault::new(
                gateway_plugin_sdk::ErrorCode::Conflict,
                "conflict",
            ));
        }
        w.revision += 1;
        w.explicit = r.window.is_some();
        if let Some(bounds) = r.window {
            w.starts_at_us = Some(bounds.starts_at_us);
            w.ends_at_us = Some(bounds.ends_at_us);
            w.used_usd = s
                .charges
                .iter()
                .filter(|(t, _)| (bounds.starts_at_us..bounds.ends_at_us).contains(t))
                .map(|(_, v)| v)
                .sum::<u32>()
                .to_string();
            s.alignments.push(key.clone());
        }
        s.writes.push(r.clone());
        s.last.insert(key.clone(), r);
        s.windows.insert(key.clone(), w.clone());
        if s.lost_response.as_ref() == Some(&key) && s.lose_release != w.explicit {
            return Err(PluginFault::new(
                gateway_plugin_sdk::ErrorCode::Uncertain,
                "lost",
            ));
        }
        Ok(w.revision)
    }
}
async fn setup(h: &Fake) {
    let mut e = Engine::load(h).await.unwrap();
    e.add("key-a", "account-a", 1000000).await.unwrap();
    e.add("key-b", "account-a", 1000000).await.unwrap();
}
fn next(h: &Fake) {
    let mut s = h.0.lock().unwrap();
    s.time = WEEK + 200000;
    s.reset_at = WEEK * 2;
}
#[tokio::test]
async fn shared_refresh_and_partial_unknown_do_not_repeat_success() {
    let h = Fake::new();
    setup(&h).await;
    assert!(h.0.lock().unwrap().alignments.is_empty());
    next(&h);
    h.0.lock().unwrap().lost_response = Some("key-b".into());
    let before = h.0.lock().unwrap().refreshes;
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().refreshes, before + 1);
    assert_eq!(h.0.lock().unwrap().alignments, vec!["key-a", "key-b"]);
    Engine::load(&h)
        .await
        .unwrap()
        .drain(WEEK + 240000)
        .await
        .unwrap();
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 240000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments.len(), 2);
    assert!(h.0.lock().unwrap().state.links["key-b"].pending.is_none());
}
#[tokio::test]
async fn failure_saving_release_intent_recovers_with_same_revision() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    // check 保存待处理、保存意图后，故障发生于交还意图落盘。
    h.0.lock().unwrap().fail_save_at = Some(5);
    assert!(
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", WEEK + 200000)
            .await
            .is_err()
    );
    h.0.lock().unwrap().fail_save_at = None;
    Engine::load(&h)
        .await
        .unwrap()
        .drain(WEEK + 240000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments, vec!["key-a", "key-b"]);
    assert!(h.0.lock().unwrap().state.links["key-a"].pending.is_none());
}
#[tokio::test]
async fn failed_intent_write_does_not_set_window() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    h.0.lock().unwrap().fail_save_at = Some(4);
    assert!(
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", WEEK + 200000)
            .await
            .is_err()
    );
    assert!(h.0.lock().unwrap().alignments.is_empty());
}
#[tokio::test]
async fn early_switch_and_manual_skip_preserve_usage() {
    let h = Fake::new();
    setup(&h).await;
    {
        let mut s = h.0.lock().unwrap();
        s.state.early_auto = false;
        s.time = 2000000;
        s.reset_at = WEEK + 1500000;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", 2000000)
        .await
        .unwrap();
    assert!(h.0.lock().unwrap().alignments.is_empty());
    assert!(matches!(
        h.0.lock().unwrap().state.links["key-a"].pending,
        Some(Pending::Confirm { .. })
    ));
    Engine::load(&h)
        .await
        .unwrap()
        .action("key-a", "skip", false, 2000000)
        .await
        .unwrap();
    assert!(h.0.lock().unwrap().alignments.is_empty());
    assert_eq!(
        h.0.lock().unwrap().state.links["key-a"].baseline.reset,
        WEEK + 1500000
    );
}
#[tokio::test]
async fn concurrent_stale_state_cannot_claim_window() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    let mut old = Engine::load(&h).await.unwrap();
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    assert!(old.check("account-a", WEEK + 200000).await.is_err());
    assert_eq!(h.0.lock().unwrap().alignments.len(), 2);
}

#[tokio::test]
async fn stale_uncommitted_intent_is_discarded() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    h.0.lock().unwrap().hang_set = true;
    let mut e = Engine::load(&h).await.unwrap();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(10),
            e.check("account-a", WEEK + 200000)
        )
        .await
        .is_err()
    );
    drop(e);
    h.0.lock().unwrap().hang_set = false;
    Engine::load(&h)
        .await
        .unwrap()
        .drain(WEEK + 600000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments, Vec::<String>::new());
    assert!(h.0.lock().unwrap().state.links["key-a"].pending.is_none());
}
#[tokio::test]
async fn pause_resume_and_accounts_are_independent() {
    let h = Fake::new();
    setup(&h).await;
    Engine::load(&h)
        .await
        .unwrap()
        .add("key-c", "account-b", 1000000)
        .await
        .unwrap();
    Engine::load(&h)
        .await
        .unwrap()
        .action("key-a", "pause", false, 1000000)
        .await
        .unwrap();
    next(&h);
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments, vec!["key-b"]);
    Engine::load(&h)
        .await
        .unwrap()
        .action("key-a", "resume", false, WEEK + 240000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments, vec!["key-b"]);
    assert_eq!(
        h.0.lock().unwrap().state.links["key-c"].baseline.reset,
        WEEK
    );
}
#[tokio::test]
async fn missing_samples_keep_baseline_and_changed_identity_requires_confirmation() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    h.0.lock().unwrap().missing_window = true;
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    assert_eq!(
        h.0.lock().unwrap().state.links["key-a"].baseline.reset,
        WEEK
    );
    assert!(h.0.lock().unwrap().alignments.is_empty());
    {
        let mut s = h.0.lock().unwrap();
        s.missing_window = false;
        s.changed_window = true;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 240000)
        .await
        .unwrap();
    assert!(matches!(
        h.0.lock().unwrap().state.links["key-a"].pending,
        Some(Pending::Changed { .. })
    ));
    assert!(h.0.lock().unwrap().alignments.is_empty());
}
#[tokio::test]
async fn budget_failure_leaves_other_keys_progressing_and_retries_only_unclaimed_key() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    h.0.lock().unwrap().fail_budget = Some("key-a".into());
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments, vec!["key-b"]);
    h.0.lock().unwrap().fail_budget = None;
    Engine::load(&h)
        .await
        .unwrap()
        .drain(WEEK + 500000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments, vec!["key-b", "key-a"]);
}
#[tokio::test]
async fn early_auto_by_default_and_unfinished_write_cannot_be_replaced() {
    let h = Fake::new();
    setup(&h).await;
    {
        let mut s = h.0.lock().unwrap();
        s.time = 2000000;
        s.reset_at = WEEK + 1500000;
        s.lost_response = Some("key-a".into());
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", 2000000)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments.len(), 2);
    assert!(
        Engine::load(&h)
            .await
            .unwrap()
            .action("key-a", "retry", false, 2000000)
            .await
            .is_err()
    );
    assert_eq!(h.0.lock().unwrap().alignments.len(), 2);
}

#[tokio::test]
async fn prolonged_outage_discards_queued_window_before_writing() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    h.0.lock().unwrap().fail_budget = Some("key-a".into());
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    h.0.lock().unwrap().fail_budget = None;
    Engine::load(&h)
        .await
        .unwrap()
        .drain(WEEK * 3)
        .await
        .unwrap();
    assert_eq!(h.0.lock().unwrap().alignments, vec!["key-b"]);
    assert!(h.0.lock().unwrap().state.links["key-a"].pending.is_none());
    {
        let mut s = h.0.lock().unwrap();
        s.time = WEEK * 3 + 200000;
        s.reset_at = WEEK * 4;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK * 3 + 200000)
        .await
        .unwrap();
    assert_eq!(
        h.0.lock().unwrap().alignments,
        vec!["key-b", "key-a", "key-b"]
    );
    assert_eq!(
        h.0.lock().unwrap().state.links["key-a"].baseline.reset,
        WEEK * 4
    );
}

#[tokio::test]
async fn beta_state_and_pending_reset_survive_display_settings() {
    use key_reset_follow::model::DisplayTimezone;
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    h.0.lock().unwrap().lost_response = Some("key-a".into());
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    let mut old = serde_json::to_value(&h.0.lock().unwrap().state).unwrap();
    old.as_object_mut().unwrap().remove("display_timezone");
    let recovered: State = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(recovered.display_timezone, DisplayTimezone::Browser);
    h.0.lock().unwrap().state = recovered;
    let mut e = Engine::load(&h).await.unwrap();
    e.state.display_timezone = DisplayTimezone::Shanghai;
    e.state.early_auto = false;
    e.save().await.unwrap();
    let after = serde_json::to_value(&h.0.lock().unwrap().state).unwrap();
    assert_eq!(after["links"], old["links"]);
    assert_eq!(after["accounts"], old["accounts"]);
    assert_eq!(h.0.lock().unwrap().alignments.len(), 2);
    assert!(serde_json::from_value::<DisplayTimezone>(serde_json::json!("unsupported")).is_err());
}

#[tokio::test]
async fn rolling_unused_window_aligns_once_when_fixed_and_records_one_event_per_key() {
    let h = Fake::new();
    setup(&h).await;
    let first = 2_000_000;
    {
        let mut s = h.0.lock().unwrap();
        s.time = first;
        s.reset_at = first + WEEK;
        s.used_percent = 0.0;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", first)
        .await
        .unwrap();
    assert!(h.0.lock().unwrap().alignments.is_empty());
    for i in 1..=12 {
        let t = first + i * 300_000;
        {
            let mut s = h.0.lock().unwrap();
            s.time = t;
            s.reset_at = t + WEEK;
        }
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", t)
            .await
            .unwrap();
        let s = h.0.lock().unwrap();
        assert!(s.alignments.is_empty(), "poll {i}");
        for key in ["key-a", "key-b"] {
            let events = &s.state.links[key].events;
            assert_eq!(events.iter().filter(|e| e.reason == "提前重置").count(), 0);
            assert!(matches!(
                s.state.links[key].phase,
                key_reset_follow::model::Phase::Settling { .. }
            ));
        }
    }
    let fixed_reset = h.0.lock().unwrap().reset_at;
    for i in 13..=15 {
        let t = first + i * 300_000;
        h.0.lock().unwrap().time = t;
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", t)
            .await
            .unwrap();
    }
    {
        let s = h.0.lock().unwrap();
        assert_eq!(s.alignments.len(), 2);
        assert_eq!(s.state.links["key-a"].baseline.reset, fixed_reset);
        assert!(matches!(
            s.state.links["key-a"].phase,
            key_reset_follow::model::Phase::Tracking
        ));
    }
    let t = first + 20 * 300_000;
    {
        let mut s = h.0.lock().unwrap();
        s.time = t;
        s.reset_at = fixed_reset + 1_500_000;
        s.used_percent = 2.0;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", t)
        .await
        .unwrap();
    let s = h.0.lock().unwrap();
    assert_eq!(s.alignments.len(), 4);
    assert_eq!(
        s.state.links["key-a"]
            .events
            .iter()
            .filter(|e| e.reason == "提前重置")
            .count(),
        2
    );
}

#[tokio::test]
async fn legacy_link_without_phase_waits_for_anchor_without_replaying_reset() {
    let h = Fake::new();
    setup(&h).await;
    let first = 2_000_000;
    {
        let mut s = h.0.lock().unwrap();
        s.time = first;
        s.reset_at = first + WEEK;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", first)
        .await
        .unwrap();
    let mut old = serde_json::to_value(&h.0.lock().unwrap().state).unwrap();
    for link in old["links"].as_object_mut().unwrap().values_mut() {
        link.as_object_mut().unwrap().remove("phase");
    }
    h.0.lock().unwrap().state = serde_json::from_value(old).unwrap();
    for i in 1..=3 {
        let t = first + i * 300_000;
        {
            let mut s = h.0.lock().unwrap();
            s.time = t;
            s.reset_at = t + WEEK;
        }
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", t)
            .await
            .unwrap();
    }
    let s = h.0.lock().unwrap();
    assert!(s.alignments.is_empty());
    assert_eq!(
        s.state.links["key-a"]
            .events
            .iter()
            .filter(|e| e.reason == "提前重置")
            .count(),
        0
    );
}

#[tokio::test]
async fn moving_candidate_never_claims_a_window() {
    let h = Fake::new();
    setup(&h).await;
    let first = 2_000_000;
    {
        let mut s = h.0.lock().unwrap();
        s.time = first;
        s.reset_at = first + WEEK;
        s.used_percent = 0.0;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", first)
        .await
        .unwrap();
    for i in 1..=20 {
        let t = first + i * 300_000;
        {
            let mut s = h.0.lock().unwrap();
            s.time = t;
            s.reset_at = first + WEEK + i * 60_000;
        }
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", t)
            .await
            .unwrap();
        let s = h.0.lock().unwrap();
        assert!(s.alignments.is_empty(), "poll {i}");
        assert!(matches!(
            s.state.links["key-a"].phase,
            key_reset_follow::model::Phase::Settling { .. }
        ));
        assert!(s.state.links["key-a"].pending.is_none());
    }
}

#[tokio::test]
async fn new_and_resumed_links_wait_for_a_floating_window_to_settle() {
    let h = Fake::new();
    let first = 2_000_000;
    {
        let mut s = h.0.lock().unwrap();
        s.time = first;
        s.reset_at = first + WEEK;
        s.used_percent = 0.0;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .add("key-a", "account-a", first)
        .await
        .unwrap();
    assert!(matches!(
        h.0.lock().unwrap().state.links["key-a"].phase,
        key_reset_follow::model::Phase::Settling { .. }
    ));
    Engine::load(&h)
        .await
        .unwrap()
        .action("key-a", "pause", false, first)
        .await
        .unwrap();
    let resumed = first + 300_000;
    {
        let mut s = h.0.lock().unwrap();
        s.time = resumed;
        s.reset_at = resumed + WEEK;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .action("key-a", "resume", false, resumed)
        .await
        .unwrap();
    for i in 2..=5 {
        let t = first + i * 300_000;
        {
            let mut s = h.0.lock().unwrap();
            s.time = t;
            s.reset_at = t + WEEK;
        }
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", t)
            .await
            .unwrap();
    }
    let s = h.0.lock().unwrap();
    assert!(s.alignments.is_empty());
    assert!(s.state.links["key-a"].pending.is_none());
}

#[tokio::test]
async fn exact_boundary_retains_new_consumption_and_recovers_either_lost_reply() {
    for release in [false, true] {
        let h = Fake::new();
        setup(&h).await;
        let start = WEEK + 345_678;
        let now = start + 274_000;
        {
            let mut s = h.0.lock().unwrap();
            s.time = now;
            s.reset_at = start + WEEK;
            s.charges = vec![
                (start * 1000 - 1, 10),
                (start * 1000, 2),
                ((now - 1) * 1000, 5),
                ((start + WEEK) * 1000, 100),
            ];
            s.lose_release = release;
            s.lost_response = Some("key-a".into());
        }
        Engine::load(&h)
            .await
            .unwrap()
            .check("account-a", now)
            .await
            .unwrap();
        {
            let mut s = h.0.lock().unwrap();
            let w = s.windows.get_mut("key-a").unwrap();
            assert_eq!(w.explicit, !release);
            assert_eq!(w.used_usd, "7");
            w.used_usd = "9".into();
        }
        for action in ["delete", "pause", "skip", "retry"] {
            assert!(
                Engine::load(&h)
                    .await
                    .unwrap()
                    .action("key-a", action, true, now)
                    .await
                    .is_err()
            );
        }
        Engine::load(&h)
            .await
            .unwrap()
            .drain(now + 600_000)
            .await
            .unwrap();
        let s = h.0.lock().unwrap();
        let w = &s.windows["key-a"];
        assert_eq!(w.used_usd, "9");
        assert_eq!(w.starts_at_us, Some(start * 1000));
        assert_eq!(w.ends_at_us, Some((start + WEEK) * 1000));
        assert!(!w.explicit);
        assert_eq!(s.writes.len(), 4);
        assert!(s.state.links["key-a"].pending.is_none());
        assert_eq!(
            s.state.links["key-a"]
                .events
                .iter()
                .filter(|e| e.reason == "正常换周")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn conflict_and_incomplete_history_never_override_another_window() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    let mut other = h.window("key-b").await.unwrap();
    other.explicit = true;
    {
        let mut s = h.0.lock().unwrap();
        s.windows.insert("key-b".into(), other.clone());
        s.history_missing = true;
    }
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    let s = h.0.lock().unwrap();
    assert!(s.writes.is_empty());
    assert_eq!(s.windows["key-b"], other);
    assert!(
        s.state
            .links
            .values()
            .all(|l| matches!(l.pending, Some(Pending::Blocked { .. })))
    );
}

#[tokio::test]
async fn manual_change_between_writes_is_not_overwritten() {
    let h = Fake::new();
    setup(&h).await;
    next(&h);
    h.0.lock().unwrap().lost_response = Some("key-a".into());
    Engine::load(&h)
        .await
        .unwrap()
        .check("account-a", WEEK + 200000)
        .await
        .unwrap();
    {
        let mut s = h.0.lock().unwrap();
        let w = s.windows.get_mut("key-a").unwrap();
        w.revision += 1;
        w.explicit = false;
        w.used_usd = "13".into();
    }
    Engine::load(&h)
        .await
        .unwrap()
        .drain(WEEK + 250000)
        .await
        .unwrap();
    let s = h.0.lock().unwrap();
    assert_eq!(s.windows["key-a"].used_usd, "13");
    assert!(matches!(
        s.state.links["key-a"].pending,
        Some(Pending::Blocked { .. })
    ));
    assert_eq!(s.writes.len(), 3);
}

#[tokio::test]
async fn legacy_unknown_and_queue_do_not_write_on_upgrade() {
    let h = Fake::new();
    setup(&h).await;
    let mut state = serde_json::to_value(h.load().await.unwrap().0).unwrap();
    let sample = state["links"]["key-a"]["baseline"].clone();
    state["links"]["key-a"]["pending"] = serde_json::json!({"kind":"unknown","sample":sample,"reason":"正常换周","before":h.budget("key-a").await.unwrap(),"error":null});
    state["links"]["key-b"]["pending"] =
        serde_json::json!({"kind":"ready","sample":sample,"reason":"正常换周"});
    h.0.lock().unwrap().state = serde_json::from_value(state).unwrap();
    let mut e = Engine::load(&h).await.unwrap();
    e.drain(1000000).await.unwrap();
    assert!(e.action("key-a", "retry", false, 1000000).await.is_err());
    assert!(matches!(
        e.state.links["key-a"].pending,
        Some(Pending::Unknown { .. })
    ));
    assert!(e.state.links["key-b"].pending.is_none());
    assert!(h.0.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn manual_early_confirmation_waits_for_fixed_time_then_aligns_only_once() {
    let h = Fake::new();
    setup(&h).await;
    let t = 2_500_000;
    {
        let mut s = h.0.lock().unwrap();
        s.state.early_auto = false;
        s.time = t;
        s.reset_at = t + WEEK;
    }
    let mut e = Engine::load(&h).await.unwrap();
    e.check("account-a", t).await.unwrap();
    h.0.lock().unwrap().time = t + 1;
    e.action("key-a", "confirm", false, t + 1).await.unwrap();
    assert!(e.state.links["key-a"].pending.is_none());
    assert!(h.0.lock().unwrap().writes.is_empty());
    for i in 1..=3 {
        h.0.lock().unwrap().time = t + i * 300_000;
        e.check("account-a", t + i * 300_000).await.unwrap();
    }
    let s = h.0.lock().unwrap();
    assert_eq!(s.alignments, ["key-a"]);
    assert!(matches!(
        s.state.links["key-b"].pending,
        Some(Pending::Confirm { .. })
    ));
}
