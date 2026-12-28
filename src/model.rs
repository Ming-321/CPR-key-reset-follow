use crate::cycle::{Decision, Sample};
use gateway_plugin_sdk::call::key_budgets::{KeyBudget, SetKeyBudgetWindowRequest};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Serialize, Deserialize)]
pub struct Event {
    pub at: i64,
    pub reason: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pending {
    Changed {
        windows: Vec<gateway_plugin_sdk::call::data::QuotaWindowFacts>,
    },
    Confirm {
        sample: Sample,
        reason: Decision,
    },
    // v0.1.16 的排队记录没有窗口操作意图，必须重新采样。
    Ready {
        sample: Sample,
        reason: String,
    },
    Window {
        sample: Sample,
        reason: String,
        request: SetKeyBudgetWindowRequest,
        error: Option<String>,
    },
    Blocked {
        error: String,
    },
    Queued {
        sample: Sample,
        reason: String,
    },
    Unknown {
        sample: Sample,
        reason: String,
        before: KeyBudget,
        error: Option<String>,
    },
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Link {
    pub key_id: String,
    pub account_id: String,
    pub baseline: Sample,
    pub paused: bool,
    pub pending: Option<Pending>,
    pub events: VecDeque<Event>,
    #[serde(default)]
    pub retry_at: i64,
    #[serde(default)]
    pub phase: Phase,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Phase {
    Tracking,
    Settling {
        candidate: Option<Sample>,
        #[serde(default)]
        reason: Option<String>,
    },
}
impl Default for Phase {
    fn default() -> Self {
        Self::Settling {
            candidate: None,
            reason: None,
        }
    }
}
impl Link {
    pub fn event(&mut self, at: i64, reason: impl Into<String>) {
        self.events.push_back(Event {
            at,
            reason: reason.into(),
        });
        while self.events.len() > 10 {
            self.events.pop_front();
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Account {
    pub sample: Option<Sample>,
    pub next_check: i64,
    pub failure_since: Option<i64>,
    pub failures: u32,
    pub error: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct State {
    pub early_auto: bool,
    #[serde(default)]
    pub display_timezone: DisplayTimezone,
    pub links: BTreeMap<String, Link>,
    pub accounts: BTreeMap<String, Account>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            early_auto: true,
            display_timezone: DisplayTimezone::default(),
            links: BTreeMap::new(),
            accounts: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub enum DisplayTimezone {
    #[default]
    #[serde(rename = "browser")]
    Browser,
    #[serde(rename = "Asia/Shanghai")]
    Shanghai,
    #[serde(rename = "UTC")]
    Utc,
}
