# Tibo Reset

[![CI](https://github.com/cute-rui/tibo-reset/actions/workflows/ci.yml/badge.svg)](https://github.com/cute-rui/tibo-reset/actions/workflows/ci.yml)

一次查询 Tibo 公布的 Codex 重置动态，按北京时间（UTC+8）显示。Rust 程序由外部 cron 唤起，检查结束后退出。可选接入[荣耀推送网关](https://github.com/cute-rui/honor-push-sdk)，无需提供 Codex 或 X 的账号。

## 获取程序

从 [GitHub Actions](https://github.com/cute-rui/tibo-reset/actions/workflows/ci.yml) 选择通过的运行，下载对应的 Artifact 并解压 ZIP。Linux ARM64（aarch64）选 `tibo-reset-linux-arm64`，Linux x86-64 选 `tibo-reset-linux-amd64`。包内有 tar.gz 和 SHA-256 文件。以下以 ARM64 为例。

```sh
sha256sum -c tibo-reset-linux-arm64.tar.gz.sha256
tar -xzf tibo-reset-linux-arm64.tar.gz
./tibo-reset           # 单次只读查询
./tibo-reset --json    # 同一结果输出一行 JSON
```

[HaiHot](https://aihot.101gpt.cc/codex-reset) 提供预计时段、确认依据和适用范围。[Codex Resets](https://codex-resets.com/) 提供预告和最近执行记录，见[公开接口](https://codex-resets.com/api/docs)。两个来源分开显示，保留同一条帖子确认上轮、预告下轮的情况。只看已经公布的预告，不使用概率预测。预计时间已过仍需等待确认。记录时间可能是发帖时间或第三方观察时间，个人额度以 Codex 用量页面为准。

## 外部 cron

不传 `--config` 时不写状态、不推送。传入[配置文件](deploy/config.example.toml)后，每次执行读取同一个状态文件。以下示例把程序放在 `/opt/tibo-reset`，配置和状态由当前 cron 用户保管。

```sh
sudo install -D -m 0755 tibo-reset /opt/tibo-reset/tibo-reset
sudo install -d -o "$(id -u)" -g "$(id -g)" -m 0700 /var/lib/tibo-reset
# 仅首次安装时复制模板，升级请保留原配置和状态
install -m 0600 config.example.toml /var/lib/tibo-reset/config.toml
/opt/tibo-reset/tibo-reset --config /var/lib/tibo-reset/config.toml
```

把[示例](deploy/crontab.example)中的这一行加到运行用户的 `crontab -e`，每 3 分钟检查一次。也可以让现有调度器执行相同命令。GitHub Actions 只负责构建、测试和验证。

```cron
*/3 * * * * /opt/tibo-reset/tibo-reset --config /var/lib/tibo-reset/config.toml --changes-only
```

`--changes-only` 在首次和事件变化时输出，异常仍写到标准错误。相对路径以配置文件目录为基准。状态目录必须可写且持久化。程序在联网前加独占锁，重叠运行会返回非零退出码，进程退出自动释放锁。单个来源失败、采集异常或超过 30 分钟未更新时，保留它之前的状态并继续处理另一个来源。两边都不可用时返回非零退出码。

## 荣耀推送

使用 [honor-push-sdk](https://github.com/cute-rui/honor-push-sdk) 的 Rust 业务客户端。先在网关完成设备绑定，再编辑 `/var/lib/tibo-reset/config.toml` 中的 `[honor]` 段。程序只调用发送接口，不会重新签发设备凭证。

| 字段 | 配置方式 |
| --- | --- |
| `enabled` | 默认关闭，配置完成后改为 `true` |
| `origin` | 网关 HTTPS 根地址。本机可用 `http://127.0.0.1:8080` |
| `device_id` | 已绑定的安装 ID，不能填手机的 PushToken |
| `api_key_file` | 取消注释后从指定文件读取网关的 `PUSH_API_KEY`。省略时使用进程环境变量 |
| `notify_on_first_run` | 默认只为每个来源建立基线。开启后首次也会发送待确认的预告，历史记录不会补发 |
| `include_credits` | 默认只推送额度重置。开启后也推送重置卡发放，卡片仍需自行兑换 |

cron 通常不继承交互终端的环境变量。推荐将业务密钥单独保存到 `/var/lib/tibo-reset/push.key`，权限设为 `0600`，并在配置里启用 `api_key_file = "push.key"`。无需在本工具或 CI 填写荣耀应用 Secret、手机 PushToken 或设备凭证。

同一轮的变化合并为一条通知，对两个来源引用同一原帖、同一状态的事件去重。网关受理后才替换状态文件。失败时返回非零退出码，下一轮会重新检查尚未记录的变化。网关超时或受理后写盘失败可能重复推送。受理结果不能证明手机已经展示通知。

## CI

[工作流](.github/workflows/ci.yml) 在 push、PR 和手动触发时，分别在两种架构的 GitHub 托管 runner 上按 Cargo.lock 构建 Release、运行测试、检查格式和 Clippy。打包后校验摘要，解压并用实际程序和配置模板再次执行[集成测试](tests/cron.rs)。测试以本地模拟接口覆盖重复执行、并发锁、来源部分失效、推送鉴权和失败重试，无需真实密钥。

手动运行时勾选 `live_sources` 可额外用 AMD64 包只读查询公开来源。该步骤不加载推送配置。
