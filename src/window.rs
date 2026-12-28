//! 周窗口的两次写入分别保存意图。宿主只对同一来源、版本和参数去重。
use crate::{
    cycle::{Sample, WEEK},
    engine::Engine,
    host::{Host, fault},
    model::{Pending, Phase},
};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::key_budgets::{ExplicitBudgetWindow, SetKeyBudgetWindowRequest, WindowPeriod},
};

fn bounds(sample: &Sample) -> Option<ExplicitBudgetWindow> {
    Some(ExplicitBudgetWindow {
        starts_at_us: sample.reset.checked_sub(WEEK)?.checked_mul(1000)?,
        ends_at_us: sample.reset.checked_mul(1000)?,
    })
}

fn current(s: &Sample, now: i64) -> bool {
    now.saturating_sub(s.observed) <= 300_000
        && now < s.reset
        && s.reset
            .checked_sub(WEEK)
            .is_some_and(|start| start <= now && start <= s.observed && s.observed < s.reset)
}

impl<H: Host> Engine<'_, H> {
    pub async fn drain(&mut self, now: i64) -> Result<(), PluginFault> {
        let mut due: Vec<_> = self
            .state
            .links
            .iter()
            .filter(|(_, l)| l.retry_at <= now)
            .filter_map(|(key, l)| match l.pending {
                Some(Pending::Window {
                    ref request,
                    error: None,
                    ..
                }) => Some((u8::from(request.window.is_some()), key.clone())),
                Some(Pending::Ready { .. } | Pending::Queued { .. }) if !l.paused => {
                    Some((2, key.clone()))
                }
                _ => None,
            })
            .collect();
        due.sort();
        for (_, key) in due.into_iter().take(8) {
            self.execute(&key, now).await?;
        }
        Ok(())
    }

    async fn defer(&mut self, key: &str, now: i64) -> Result<(), PluginFault> {
        let link = self.state.links.get_mut(key).unwrap();
        link.retry_at = now
            + if matches!(link.pending, Some(Pending::Window { .. })) {
                30_000
            } else {
                300_000
            };
        self.save().await
    }

    async fn resample(&mut self, key: &str, now: i64) -> Result<(), PluginFault> {
        let l = self.state.links.get_mut(key).unwrap();
        l.pending = None;
        l.retry_at = 0;
        self.state
            .accounts
            .entry(l.account_id.clone())
            .or_default()
            .next_check = now;
        self.save().await
    }

    async fn hold(&mut self, key: &str, message: &str) -> Result<(), PluginFault> {
        if let Some(Pending::Window { error, .. }) =
            &mut self.state.links.get_mut(key).unwrap().pending
        {
            *error = Some(message.into());
        }
        self.save().await
    }

    async fn block(&mut self, key: &str, now: i64, error: &str) -> Result<(), PluginFault> {
        let link = self.state.links.get_mut(key).unwrap();
        link.pending = Some(Pending::Blocked {
            error: error.into(),
        });
        link.event(now, error);
        self.save().await
    }

    pub(super) async fn execute(&mut self, key: &str, now: i64) -> Result<(), PluginFault> {
        let (sample, reason, mut request) = match self.state.links[key].pending.clone() {
            Some(Pending::Ready { .. }) => return self.resample(key, now).await,
            Some(Pending::Queued { sample, reason }) => {
                if !current(&sample, now) {
                    return self.resample(key, now).await;
                }
                let Some(window) = bounds(&sample) else {
                    return self.block(key, now, "周窗口时间超出范围").await;
                };
                let Ok(before) = self.host.window(key).await else {
                    return self.defer(key, now).await;
                };
                if before.explicit {
                    return self.block(key, now, "周窗口已被其他操作控制，未接管").await;
                }
                let request = SetKeyBudgetWindowRequest {
                    client_key_id: key.into(),
                    period: WindowPeriod::Weekly,
                    expected_revision: before.revision,
                    window: Some(window),
                };
                self.save_request(key, &sample, &reason, &request).await?;
                (sample, reason, request)
            }
            Some(Pending::Window {
                sample,
                reason,
                request,
                ..
            }) => {
                if request.client_key_id != key
                    || request.period != WindowPeriod::Weekly
                    || (request.window.is_some() && request.window != bounds(&sample))
                {
                    return Err(fault("周窗口操作与关联不符，已停止处理"));
                }
                // 过期意图不能首次设置窗口；已提交的设置仍须确认来源并交还。
                if request.window.is_some() && !current(&sample, now) {
                    let Ok(stored) = self.host.window(key).await else {
                        return self.defer(key, now).await;
                    };
                    if stored.revision == request.expected_revision {
                        return self.resample(key, now).await;
                    }
                }
                (sample, reason, request)
            }
            _ => return Ok(()),
        };
        loop {
            let revision = match self.host.write_window(request.clone()).await {
                Ok(revision) => revision,
                Err(e)
                    if matches!(
                        e.code,
                        ErrorCode::Conflict
                            | ErrorCode::InvalidInput
                            | ErrorCode::PermissionDenied
                            | ErrorCode::Rejected
                            | ErrorCode::Unsupported
                    ) =>
                {
                    if e.code == ErrorCode::Rejected {
                        // 宿主窗口接口以 rejected 表示 Key 不存在。
                        return self.block(key, now, "找不到 Key，请核对关联").await;
                    }
                    // 版本冲突时不拿新版本覆盖。仍显式受控时保留交还责任，等待人工核实。
                    let Ok(stored) = self.host.window(key).await else {
                        return self.defer(key, now).await;
                    };
                    if stored.explicit {
                        return self
                            .hold(key, "窗口版本冲突，请核实控制方，不要停用插件")
                            .await;
                    }
                    let message = if e.code == ErrorCode::Conflict {
                        "窗口版本冲突或费用历史不完整，请核对后更新基线"
                    } else {
                        "宿主拒绝窗口操作，请核对插件权限和版本"
                    };
                    return self.block(key, now, message).await;
                }
                Err(_) => return self.defer(key, now).await,
            };
            if request.window.take().is_some() {
                request.expected_revision = revision;
                self.save_request(key, &sample, &reason, &request).await?;
                continue;
            }
            return self.verify(key, now, sample, reason, revision).await;
        }
    }

    async fn verify(
        &mut self,
        key: &str,
        now: i64,
        sample: Sample,
        reason: String,
        revision: u64,
    ) -> Result<(), PluginFault> {
        let Ok(stored) = self.host.window(key).await else {
            return self.defer(key, now).await;
        };
        let target = bounds(&sample).ok_or_else(|| fault("无效的周窗口时间"))?;
        // 到期后 CPR 可能已经自然滚动，不能为了校验再次写回旧窗口。
        if stored.explicit {
            return self.hold(key, "周窗口仍受控制，请核对后恢复").await;
        }
        if stored.revision != revision
            || (now < sample.reset
                && (stored.starts_at_us != Some(target.starts_at_us)
                    || stored.ends_at_us != Some(target.ends_at_us)))
        {
            return self
                .block(key, now, "交还后周窗口已变化，请核对当前用量和周期")
                .await;
        }
        // 结算可能恰好夹在两次读取之间，此时只重查，不以金额差触发新设置。
        if now < sample.reset {
            let Ok(budget) = self.host.budget(key).await else {
                return self.defer(key, now).await;
            };
            if budget.weekly_used_usd != stored.used_usd
                || budget.weekly_resets_at_ms != Some(sample.reset)
            {
                let Ok(check) = self.host.window(key).await else {
                    return self.defer(key, now).await;
                };
                if check != stored {
                    return self.defer(key, now).await;
                }
                return self
                    .block(key, now, "交还后预算与窗口读数不符，请核对周用量")
                    .await;
            }
        }
        let l = self.state.links.get_mut(key).unwrap();
        l.baseline = sample;
        l.phase = Phase::Tracking;
        l.pending = None;
        l.retry_at = 0;
        l.event(now, reason);
        self.save().await
    }

    async fn save_request(
        &mut self,
        key: &str,
        sample: &Sample,
        reason: &str,
        request: &SetKeyBudgetWindowRequest,
    ) -> Result<(), PluginFault> {
        let l = self.state.links.get_mut(key).unwrap();
        l.pending = Some(Pending::Window {
            sample: sample.clone(),
            reason: reason.into(),
            request: request.clone(),
            error: None,
        });
        l.retry_at = 0;
        self.save().await
    }
}
