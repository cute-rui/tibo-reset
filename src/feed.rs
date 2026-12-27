use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub type Time = DateTime<FixedOffset>;
pub const HAIHOT: &str = "HaiHot";
pub const CODEX: &str = "Codex Resets";
pub const HAIHOT_SITE: &str = "https://aihot.101gpt.cc/codex-reset";
pub const CODEX_SITE: &str = "https://codex-resets.com";

fn beijing() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

pub fn now() -> Time {
    Utc::now().with_timezone(&beijing())
}

fn timestamp(value: &Value) -> Result<Time> {
    let text = value.as_str().context("缺少时间")?;
    Ok(DateTime::parse_from_rfc3339(text)?.with_timezone(&beijing()))
}

fn optional_time(value: &Value) -> Result<Option<Time>> {
    (!value.is_null()).then(|| timestamp(value)).transpose()
}

fn text(value: &Value) -> Result<&str> {
    let s = value.as_str().context("缺少文本字段")?;
    ensure!(!s.is_empty() && !s.contains(char::is_control), "无效文本");
    Ok(s)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Reset,
    Credit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Announced,
    Window,
    Overdue,
    InProgress,
    Likely,
    Confirmed,
    Observed,
    Executed,
}

impl State {
    fn pending(at: Time, start: Option<Time>, end: Option<Time>) -> Self {
        if end.is_some_and(|t| at >= t) {
            Self::Overdue
        } else if start.is_some_and(|t| at >= t) && end.is_some() {
            Self::Window
        } else {
            Self::Announced
        }
    }

    pub fn landed(self) -> bool {
        matches!(self, Self::Confirmed | Self::Observed | Self::Executed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub kind: Kind,
    pub state: State,
    pub reported_at: Option<Time>,
    pub start: Option<Time>,
    pub end: Option<Time>,
    pub url: Option<String>,
    pub scope: String,
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            Kind::Reset => "额度重置",
            Kind::Credit => "重置卡发放",
        };
        let label = match self.state {
            State::Announced => "已预告，待确认",
            State::Window => "在预计时段内，待确认",
            State::Overdue => "预计时间已到，待确认",
            State::InProgress => "下发中，待确认",
            State::Likely => "推测已完成，未确认",
            State::Confirmed => "来源已确认",
            State::Observed => "有到账记录",
            State::Executed => "来源标记已执行",
        };
        write!(f, "{kind} · {label}")?;
        let fmt = "%m-%d %H:%M";
        match (self.start, self.end) {
            (Some(a), Some(b)) if a != b => {
                let end_fmt = if a.date_naive() == b.date_naive() {
                    "%H:%M"
                } else {
                    fmt
                };
                write!(f, " · 预计 {}–{}", a.format(fmt), b.format(end_fmt))?;
            }
            (Some(t), _) | (_, Some(t)) => write!(f, " · 预计 {}", t.format(fmt))?,
            _ => {}
        }
        if let Some(t) = self.reported_at {
            write!(f, " · 记录于 {}", t.format(fmt))?;
        }
        if !self.scope.is_empty() {
            write!(f, " · {}", self.scope)?;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Events {
    pub current: Option<Event>,
    pub latest: Option<Event>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub url: &'static str,
    pub updated_at: Time,
    pub warning: Option<&'static str>,
    #[serde(flatten)]
    pub events: Events,
}

impl Report {
    fn new(url: &'static str, at: Time, updated_at: Time, events: Events) -> Self {
        let warning = if at - updated_at > TimeDelta::minutes(30) {
            Some("来源超过 30 分钟未更新")
        } else if updated_at - at > TimeDelta::minutes(5) {
            Some("来源时间异常")
        } else {
            None
        };
        Self {
            url,
            updated_at,
            warning,
            events,
        }
    }
}

// A missing field means an incompatible API. Only an explicit null means no event.
fn slot(
    data: &Value,
    key: &str,
    parse: impl FnOnce(&Value) -> Result<Event>,
) -> Result<Option<Event>> {
    let item = data.get(key).context("缺少事件字段")?;
    (!item.is_null()).then(|| parse(item)).transpose()
}

fn post_link(value: &Value) -> Option<String> {
    let link = text(value).ok()?;
    link.starts_with("https://x.com/").then(|| link.to_owned())
}

fn codex_event(item: &Value, scheduled: bool, at: Time) -> Result<Event> {
    let kind = match text(&item["reset_type"])? {
        "regular" => Kind::Reset,
        "banked" => Kind::Credit,
        _ => bail!("未知重置类型"),
    };
    let source = &item["source"];
    let (state, end) = if scheduled {
        let end = optional_time(&item["scheduled_for"])?;
        (State::pending(at, None, end), end)
    } else {
        let state = match text(&source["type"])? {
            "observed" => State::Observed,
            "x_post" => State::Executed,
            _ => bail!("未知记录来源"),
        };
        (state, None)
    };
    Ok(Event {
        id: text(&item["id"])?.into(),
        kind,
        state,
        reported_at: Some(timestamp(&item["announced_at"])?),
        start: None,
        end,
        url: post_link(&source["url"]),
        scope: String::new(),
    })
}

pub fn codex(payload: &Value, at: Time) -> Result<Report> {
    let data = &payload["data"];
    // A single post can confirm one round and announce the next. Keep both slots.
    let events = Events {
        current: slot(data, "scheduled_reset", |v| codex_event(v, true, at))?,
        latest: slot(data, "latest_reset", |v| codex_event(v, false, at))?,
    };
    Ok(Report::new(
        CODEX_SITE,
        at,
        timestamp(&payload["meta"]["generated_at"])?,
        events,
    ))
}

fn haihot_event(item: &Value, at: Time) -> Result<Event> {
    let kind = match text(&item["type"])? {
        "direct_reset" => Kind::Reset,
        "reset_credit" => Kind::Credit,
        _ => bail!("未知重置类型"),
    };
    let info = &item["presentation"];
    let status = info["status"].as_str().or_else(|| item["status"].as_str());
    let window = if item["estimate"].is_null() {
        &item["schedule"]
    } else {
        &item["estimate"]
    };
    let (start, end) = if status == Some("confirmed") {
        (None, None)
    } else {
        (
            optional_time(&window["from"])?,
            optional_time(&window["through"])?,
        )
    };
    ensure!(
        !matches!((start, end), (Some(a), Some(b)) if a > b),
        "预计时段顺序错误"
    );
    let state = match status {
        Some("confirmed") if item["confirmationBasis"] == "receipt_review" => State::Observed,
        Some("confirmed") => State::Confirmed,
        Some("announced") => State::pending(at, start, end),
        Some("expired_unconfirmed") => State::Overdue,
        Some("in_progress") => State::InProgress,
        Some("likely_completed") => State::Likely,
        _ => bail!("未知重置状态"),
    };
    let reported_at = [
        &item["confirmedAt"],
        &info["reportedAt"],
        &item["updatedAt"],
    ]
    .into_iter()
    .find(|v| !v.is_null())
    .map(timestamp)
    .transpose()?;
    let scope = info["audienceZh"]
        .as_str()
        .or_else(|| item["scope"].as_str())
        .unwrap_or_default();
    ensure!(!scope.contains(char::is_control), "无效适用范围");
    Ok(Event {
        id: text(&item["id"])?.into(),
        kind,
        state,
        reported_at,
        start,
        end,
        url: post_link(&item["posts"][0]["url"]),
        scope: scope.into(),
    })
}

pub fn haihot(payload: &Value, at: Time) -> Result<Report> {
    let monitor = &payload["monitor"];
    let updated =
        optional_time(&monitor["lastVerifiedAt"])?.unwrap_or(timestamp(&payload["checkedAt"])?);
    let events = Events {
        current: slot(payload, "current", |v| haihot_event(v, at))?,
        latest: slot(payload, "lastLanded", |v| haihot_event(v, at))?,
    };
    let mut report = Report::new(HAIHOT_SITE, at, updated, events);
    if monitor["status"].as_str().is_some_and(|s| s != "healthy") {
        report.warning = Some("上游采集异常");
    }
    Ok(report)
}

pub async fn fetch(
    client: &Client,
    url: &str,
    parse: fn(&Value, Time) -> Result<Report>,
) -> Result<Report> {
    let mut response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(bytes.len() + chunk.len() <= 1024 * 1024, "响应过大");
        bytes.extend_from_slice(&chunk);
    }
    parse(&serde_json::from_slice(&bytes)?, now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at() -> Time {
        timestamp(&json!("2026-12-26T16:00:00Z")).unwrap()
    }

    #[test]
    fn forecast_is_not_an_announcement_or_a_missing_field() {
        let mut payload = json!({
            "meta":{"generated_at":at()},
            "data":{"latest_reset":null,"active_watch":{"level":"strong"}}
        });
        assert!(codex(&payload, at()).is_err());
        payload["data"]["scheduled_reset"] = Value::Null;
        assert_eq!(codex(&payload, at()).unwrap().events, Events::default());
    }

    #[test]
    fn one_post_can_refer_to_two_rounds() {
        let post = json!({"id":"123","reset_type":"regular",
            "announced_at":"2026-12-26T15:00:00Z","scheduled_for":"2026-12-26T22:34:01Z",
            "source":{"type":"x_post","url":"https://x.com/thsottiaux/status/123"}});
        let payload = json!({"data":{"latest_reset":post,"scheduled_reset":post},"meta":{"generated_at":at()}});
        let events = codex(&payload, at()).unwrap().events;
        let latest = events.latest.unwrap();
        let current = events.current.unwrap();
        assert_eq!(latest.id, current.id);
        assert_eq!(latest.state, State::Executed);
        assert_eq!(current.state, State::Announced);
        assert!(current.to_string().contains("12-27 06:34"));
    }

    #[test]
    fn passing_the_estimated_window_is_not_confirmation() {
        let mut item = json!({"type":"direct_reset","id":"a","status":"announced",
            "estimate":{"from":"2026-12-26T23:30:00+08:00","through":"2026-12-27T01:00:00+08:00"}});
        let in_window = haihot_event(&item, at()).unwrap();
        assert_eq!(in_window.state, State::Window);
        assert!(in_window.to_string().contains("12-26 23:30–12-27 01:00"));
        let after = at() + TimeDelta::hours(1);
        assert_eq!(haihot_event(&item, after).unwrap().state, State::Overdue);
        item["presentation"] = json!({"status":"likely_completed"});
        assert_eq!(haihot_event(&item, after).unwrap().state, State::Likely);
    }

    #[test]
    fn distinguishes_credits_and_observations() {
        let item = json!({"type":"reset_credit","id":"b","status":"confirmed","confirmationBasis":"receipt_review"});
        let event = haihot_event(&item, at()).unwrap();
        assert_eq!(event.kind, Kind::Credit);
        assert_eq!(event.state, State::Observed);
        assert!(!event.to_string().contains("额度重置"));
        let banked =
            json!({"id":"c","reset_type":"banked","announced_at":at(),"scheduled_for":null});
        assert_eq!(codex_event(&banked, true, at()).unwrap().kind, Kind::Credit);
    }

    #[test]
    fn rejects_invalid_times_and_terminal_controls() {
        assert!(timestamp(&json!("2026-12-27T00:00:00")).is_err());
        let item = json!({"type":"direct_reset","id":"a","status":"confirmed","scope":"\x1b[2J"});
        assert!(haihot_event(&item, at()).is_err());
        let reversed = json!({"type":"direct_reset","id":"a","status":"announced",
            "schedule":{"from": at(), "through": at() - TimeDelta::minutes(1)}});
        assert!(haihot_event(&reversed, at()).is_err());
    }

    #[test]
    fn stale_or_degraded_monitor_is_flagged() {
        let mut payload = json!({"checkedAt":at(),"current":null,"lastLanded":null});
        assert!(
            haihot(&payload, at() + TimeDelta::minutes(31))
                .unwrap()
                .warning
                .is_some()
        );
        payload["monitor"] = json!({"status":"degraded"});
        assert!(haihot(&payload, at()).unwrap().warning.is_some());
    }
}
