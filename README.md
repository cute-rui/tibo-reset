# Tibo Reset

[![CI](https://github.com/cute-rui/tibo-reset/actions/workflows/ci.yml/badge.svg)](https://github.com/cute-rui/tibo-reset/actions/workflows/ci.yml)

Rust 单次查询 [HaiHot](https://aihot.101gpt.cc/codex-reset) 和 [Codex Resets](https://codex-resets.com/) 的 Tibo 重置记录，按北京时间显示。由外部 cron 调度，可选接入[荣耀推送网关](https://github.com/cute-rui/honor-push-sdk)。

从 GitHub Actions 下载对应架构的 Linux 构建包，解压后运行 `./tibo-reset` 或 `./tibo-reset --json`。持续监控请参考[配置示例](deploy/config.example.toml)和[用户 crontab](deploy/crontab.example)。
