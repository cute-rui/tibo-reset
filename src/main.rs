mod feed;
mod monitor;

use anyhow::{Result, ensure};
use clap::Parser;
use feed::{CODEX, HAIHOT};
use monitor::{Monitor, Reports, Sources};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(
    version,
    about = "查询一次 Tibo 的 Codex 重置动态，定时运行请用外部 cron"
)]
struct Args {
    /// 读取 TOML 配置并记录状态。省略时只查询，不写状态、不推送
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// 输出一行 JSON
    #[arg(long)]
    json: bool,
    /// 状态未变化时不输出常规结果，适合 cron
    #[arg(long, requires = "config")]
    changes_only: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = Args::parse();
    let mut monitor = args.config.as_deref().map(Monitor::open).transpose()?;
    let defaults = Sources::default();
    let urls = monitor.as_ref().map_or(&defaults, |m| &m.sources);
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("tibo-reset/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let (hot, codex) = tokio::join!(
        feed::fetch(&http, &urls.haihot, feed::haihot),
        feed::fetch(&http, &urls.codex_resets, feed::codex),
    );
    let mut reports = Reports::new();
    let mut errors = BTreeMap::new();
    for (name, result) in [(HAIHOT, hot), (CODEX, codex)] {
        match result {
            Ok(report) => {
                if let Some(warning) = report.warning {
                    eprintln!("{name}  {warning}");
                }
                reports.insert(name, report);
            }
            Err(err) => {
                let cause = match err.downcast_ref::<reqwest::Error>() {
                    Some(e) => e
                        .status()
                        .map_or_else(|| "网络请求失败".into(), |s| s.to_string()),
                    None => format!("解析失败，{err}"),
                };
                eprintln!("{name}  {cause}");
                errors.insert(name, cause);
            }
        }
    }
    let changed = match &mut monitor {
        Some(m) => m.update(&reports).await?,
        None => true,
    };
    let usable = reports.values().any(|r| r.warning.is_none());
    if changed || !args.changes_only || !usable {
        let at = feed::now();
        if args.json {
            println!(
                "{}",
                json!({"checked_at": at, "sources": reports, "errors": errors})
            );
        } else {
            println!("Tibo / Codex  {} 北京时间", at.format("%Y-%m-%d %H:%M:%S"));
            for (name, report) in &reports {
                println!(
                    "{name}  {}  更新于 {}  {}",
                    report.url,
                    report.updated_at.format("%m-%d %H:%M"),
                    report.warning.unwrap_or("")
                );
                if let Some(event) = &report.events.current {
                    println!("  本轮预告  {event}");
                    if let Some(link) = &event.url {
                        println!("    {link}");
                    }
                } else {
                    println!("  暂无待生效的预告");
                }
                if let Some(event) = &report.events.latest {
                    println!("  最近记录  {event}");
                    if let Some(link) = &event.url
                        && !report
                            .events
                            .current
                            .as_ref()
                            .is_some_and(|c| c.url == event.url)
                    {
                        println!("    {link}");
                    }
                }
            }
        }
    }
    ensure!(usable, "两个来源均不可用或已过期");
    Ok(())
}
