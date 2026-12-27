use crate::feed::{Event, Events, Kind, Report};
use anyhow::{Context, Result, ensure};
use honor_push_sdk::{Client, Message, valid_device_id};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub type Reports = BTreeMap<&'static str, Report>;
type History = BTreeMap<String, Events>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub state_file: PathBuf,
    #[serde(default)]
    pub sources: Sources,
    #[serde(default)]
    pub honor: Honor,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sources {
    pub haihot: String,
    pub codex_resets: String,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            haihot: "https://aihot.101gpt.cc/api/site/codex-reset".into(),
            codex_resets: "https://codex-resets.com/api/v1/status".into(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Honor {
    enabled: bool,
    origin: String,
    device_id: String,
    api_key_file: Option<PathBuf>,
    include_credits: bool,
    notify_on_first_run: bool,
}

impl Honor {
    fn connect(&self, dir: &Path) -> Result<Option<Client>> {
        if !self.enabled {
            return Ok(None);
        }
        ensure!(valid_device_id(&self.device_id), "荣耀推送 device_id 无效");
        let key = match &self.api_key_file {
            Some(path) => fs::read_to_string(dir.join(path)).context("无法读取推送密钥文件")?,
            None => env::var("PUSH_API_KEY")
                .map_err(|_| anyhow::anyhow!("缺少或无法读取 PUSH_API_KEY"))?,
        };
        Ok(Some(Client::new(&self.origin, key.trim_end())?))
    }
}

pub struct Monitor {
    pub sources: Sources,
    honor: Honor,
    client: Option<Client>,
    path: PathBuf,
    _lock: File,
    history: History,
}

impl Monitor {
    pub fn open(file: &Path) -> Result<Self> {
        let dir = file.parent().context("无效配置路径")?;
        let input = fs::read_to_string(file).context("无法读取配置文件")?;
        let config: Config = toml::from_str(&input)
            .map_err(|_| anyhow::anyhow!("配置文件格式或字段有误，请对照 config.example.toml"))?;
        let client = config.honor.connect(dir)?;
        let path = dir.join(config.state_file);
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .context("无法创建锁文件，请检查状态目录")?;
        lock.try_lock()
            .context("无法加锁，已有检查在进行或文件系统不支持锁")?;
        let history = match fs::read(&path) {
            Ok(data) => {
                serde_json::from_slice(&data).context("状态文件损坏，已停止以免重复发送")?
            }
            Err(err) if err.kind() == ErrorKind::NotFound => History::new(),
            Err(err) => return Err(err.into()),
        };
        Ok(Self {
            sources: config.sources,
            honor: config.honor,
            client,
            path,
            _lock: lock,
            history,
        })
    }

    pub async fn update(&mut self, reports: &Reports) -> Result<bool> {
        let mut next = self.history.clone();
        for (&name, report) in reports {
            if report.warning.is_none() {
                next.insert(name.to_owned(), report.events.clone());
            }
        }
        if self.history == next {
            return Ok(false);
        }
        // Stage the new state before sending; only advance after gateway acceptance.
        let tmp = NamedTempFile::new_in(self.path.parent().context("无效状态路径")?)?;
        serde_json::to_writer(&tmp, &next)?;
        tmp.as_file().sync_all()?;
        if let Some(client) = &self.client {
            let changes = notifications(&self.history, reports, &self.honor);
            if !changes.is_empty() {
                let body = changes.join("\n");
                let message = Message::notification("Tibo · Codex 动态（北京时间）", body);
                client
                    .send(&self.honor.device_id, message)
                    .await
                    .map_err(|err| match err {
                        honor_push_sdk::Error::Rejected { status, .. } => {
                            anyhow::anyhow!("荣耀网关拒绝推送，HTTP {status}")
                        }
                        _ => anyhow::anyhow!("荣耀网关请求异常，送达状态未知"),
                    })?;
            }
        }
        tmp.persist(&self.path).context("无法提交状态文件")?;
        self.history = next;
        Ok(true)
    }
}

fn same_post(a: &Event, b: &Event) -> bool {
    a.kind == b.kind
        && a.url.is_some()
        && a.url == b.url
        && (a.state == b.state || (a.state.landed() && b.state.landed()))
}

fn notifications(history: &History, reports: &Reports, honor: &Honor) -> Vec<String> {
    let mut sent: Vec<&Event> = Vec::new();
    let mut lines = Vec::new();
    for (&name, report) in reports {
        if report.warning.is_some() {
            continue;
        }
        let old = history.get(name);
        let events = &report.events;
        for (new, prior) in [
            (
                events.current.as_ref(),
                old.and_then(|e| e.current.as_ref()),
            ),
            (events.latest.as_ref(), old.and_then(|e| e.latest.as_ref())),
        ] {
            let Some(new) = new else { continue };
            if prior == Some(new) || (new.kind == Kind::Credit && !honor.include_credits) {
                continue;
            }
            // Seed history quietly. Never send a previous round on first contact.
            if old.is_none() && (!honor.notify_on_first_run || events.current.as_ref() != Some(new))
            {
                continue;
            }
            // Suppress duplicate confirmations from another feed, but keep changes
            // to the scheduled time on the same feed.
            let already_reported = history.iter().any(|(source, e)| {
                source != name
                    && [&e.current, &e.latest]
                        .into_iter()
                        .flatten()
                        .any(|p| same_post(p, new))
            });
            if sent.iter().any(|p| same_post(p, new))
                || (already_reported && !prior.is_some_and(|p| same_post(p, new)))
            {
                continue;
            }
            sent.push(new);
            let brief: String = new.to_string().chars().take(160).collect();
            lines.push(format!("{brief} {}", report.url));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::{self, HAIHOT};
    use serde_json::json;

    fn feed_with(kind: &str) -> Reports {
        let at = feed::now();
        let report = feed::haihot(
            &json!({
                "checkedAt":at,
                "current":{"id":"new","type":kind,"status":"announced"},
                "lastLanded":{"id":"old","type":"direct_reset","status":"confirmed"}
            }),
            at,
        )
        .unwrap();
        Reports::from([(HAIHOT, report)])
    }

    #[test]
    fn first_contact_never_replays_the_previous_round() {
        let reports = feed_with("direct_reset");
        let history = History::new();
        let mut honor = Honor::default();
        assert!(notifications(&history, &reports, &honor).is_empty());
        honor.notify_on_first_run = true;
        let lines = notifications(&history, &reports, &honor);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("待确认"));
    }

    #[test]
    fn credits_are_opt_in_and_bad_sources_are_silent() {
        let mut reports = feed_with("reset_credit");
        let history = History::from([(
            HAIHOT.to_owned(),
            Events {
                current: None,
                latest: reports[HAIHOT].events.latest.clone(),
            },
        )]);
        let mut honor = Honor::default();
        assert!(notifications(&history, &reports, &honor).is_empty());
        honor.include_credits = true;
        assert_eq!(notifications(&history, &reports, &honor).len(), 1);
        reports.get_mut(HAIHOT).unwrap().warning = Some("stale");
        assert!(notifications(&history, &reports, &honor).is_empty());
    }
}
