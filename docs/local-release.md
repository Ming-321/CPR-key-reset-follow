# 本地构建与发布

从待发布提交构建。Linux 原生构建与交叉编译命令如下。需要 Rust 1.99.1（含 rustfmt、clippy）、Node 24、pnpm 12.6.0，以及目标架构的 C 编译器。ARM64 主机上的 x86_64 交叉编译使用 x86_64-linux-gnu-gcc。

## 检查与编译

在插件仓库执行：

```sh
cargo +1.99.1 fmt --check
cargo +1.99.1 clippy --all-targets --locked -- -D warnings
cargo +1.99.1 test --locked
pnpm --dir frontend install --frozen-lockfile
pnpm --dir frontend lint
pnpm --dir frontend test
pnpm --dir frontend build
cargo +1.99.1 build --release --locked --target aarch64-unknown-linux-gnu
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
  cargo +1.99.1 build --release --locked --target x86_64-unknown-linux-gnu
```

如设置 CARGO_TARGET_DIR，后续二进制路径需相应替换。交叉编译通过不代表目标架构运行测试通过。

## macOS 交叉编译

macOS ARM64 可使用 Rust 1.99.1、cargo-zigbuild 和 Zig 构建 Linux 安装包。先安装两个 Rust target，再分别执行：

```sh
rustup target add aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu
cargo zigbuild --release --locked --target aarch64-unknown-linux-gnu.2.31
cargo zigbuild --release --locked --target x86_64-unknown-linux-gnu.2.31
```

这将 glibc 兼容基线设为 2.31；输出仍位于不带 `.2.31` 的 target 目录。使用 `file` 核对 ELF 架构，不能把 macOS 测试通过视为 Linux 运行测试通过。打包 CLI 可在 macOS 从同一固定宿主提交构建。

## 打包

检出官方 CPR v3.70.0 提交 `e110812fe1b6726459ce709ec11e7cb4f59c9643`，在其目录运行：

```sh
cargo +1.99.1 build --manifest-path backend/Cargo.toml -p codex-proxy-plugin-cli --locked
```

返回插件仓库，设置 CPR_PLUGIN 为上述构建产生的 cpr-plugin 绝对路径：

```sh
for target in aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu; do
  "$CPR_PLUGIN" package --manifest plugin.json \
    --binary "target/$target/release/key-reset-follow" --target "$target" \
    --resource-map web=frontend/dist --output-dir dist
done
(cd dist && sha256sum --check *.sha256)
```

检查包内 manifest 的 RPC 为 9、management 为 2，并核对实际二进制架构和动态库要求。Key 重置 maintenance 为 1。

## 发布

CI 仅手动触发，不在 push、PR 或标签事件上自动构建。本地全部检查成功后，将真实结果及未验证范围记入 PR；有 check 分支保护时，在用户授权下回报相应提交状态，再按仓库规则合并。不得给未检查的提交报告成功。

标签对应实际产物源码，且与 plugin.json 版本相同。创建正式 GitHub Release，上传两个 tar.gz 及对应 sha256；不覆盖已有标签或附件。上传后下载公开附件并核对校验值。

页面入口通过 `codex-proxy-ui-theme-prefix=cp` 声明所用 UI v0.3.0 的主题命名空间，宿主桥据此写入 `--cp-*` Token。保留该声明才能接收宿主主题更新。

## 隔离宿主验收

使用独立的官方 CPR v3.70.0、专用 PostgreSQL 和 Redis、合成 Codex 账号和可控的额度响应。不要改生产服务。记录宿主版本、包名、架构和实际观察；不要附账号、密钥、地址或原始日志。

1. **安装**：核对候选包校验文件，上传本机架构的正常包，启用后打开管理页面，保存时区和提前重置开关。添加两个使用同一账号的测试 Key，确认首次只建基线，暂停再恢复也不写预算。查看至少一轮定时维护，验证「立即检查」和页面重载。旧状态兼容可另用 `cargo test --locked --test recovery` 的合成样本验证，注明未在真实实例升级。
2. **跨周**：用可控时间或跨时间点的测试记录，在账号上报的唯一 `codex:604800s` 周窗口内设置非零点边界 T，例如周三 14:37:25。先使插件识别一次新周期并对齐到 T，在零点前后各完成一笔消费，到 T 前两笔仍在同一周。确认界面两行均为 T，交还后停用隔离插件。T 后在预算内发起请求应成功，再启用。令账号上报的新结束时间为 T 加 7 天，T 后至少 3 分钟再检查。核对新周只计入 T 起完成的请求，重查或重启不改变消费。漂移时应等待固定，停止漂移后用两次间隔至少 5 分钟的刷新确认。
3. **冲突和恢复**：关闭提前自动对齐，提前重置应等确认；缺失或旧样本不触发写入。用其他测试操作占用一个 Key 的周窗口，或用缺少费用历史的测试备份验证冲突不覆盖，另一个 Key 仍正常处理。按下节丢弃两种回执，验证待恢复期间不能暂停、解绑或跳过，恢复后只记一次事件。若两次写入间另有手动修改，必须保留该修改。

### 故障注入（仅用于隔离环境）

单独构建测试入口，例如 `cargo build --release --locked --example fault-proxy --target x86_64-unknown-linux-gnu`。将同架构的正常插件二进制放到隔离容器中可执行的位置。在独立临时输出目录重用上面的打包命令，将 `--binary` 指向测试入口，用单独的干净测试环境安装此测试包，不覆盖正常包。代理从容器内 `/app/.runtime/data/follow-fault.json` 读取以下配置，确保进程对标记目录有写权限：

```json
{"binary":"/app/.runtime/data/follow-test-bin","marker":"/app/.runtime/data/set-once","stage":"set"}
```

触发一个稳定的新周期。代理收到匹配的成功回执后创建标记并中止进程；标记存在时不再注入。确认标记出现，再产生一笔消费，恢复同一插件实例，核实该笔消费保留、窗口最终交还。将 stage 改为 `release` 并改用新的标记路径，重启测试进程后用另一次换周重复。未创建标记不算验证通过。

交付结果请分别写明：安装与状态、非零点边界、停用跨周、冲突与两种回执丢失。未复现的场景标为未测，不能以正常加载代替计费验证。
