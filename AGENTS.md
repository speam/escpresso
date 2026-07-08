# escpresso — 项目约定（StoreHub LAN Thermal Printer Simulator）

## 分支策略（只用 main）
- **所有开发直接在 `main` 上进行**，不再开 feature / fix 分支，也不走 PR 流程。
- 远端认 `fork`（`speam/escpresso`），`main` 跟踪 `fork/main`。
- `origin`（`jflaflamme/escpresso`）是上游原作者仓库，**只读，绝不往它推送**。

## 面向用户的功能变更（必做）
- 新增或修改**面向用户**的功能后，必须同步更新 `packaging/README-team.txt`
  （随 DMG 分发的用户说明），保持**简洁实用**——覆盖怎么用即可，不堆实现细节。
- 然后**重新打包**：`bash packaging/build-app.sh`
  （产出 universal `.app` + `.dmg` + `.zip` 到 `dist/`）。

## 发布到 Lark 文档（每次更新 / bug fix 后必问）
- 每次完成更新或修复后，**主动询问用户是否要发布一个新版本到 Lark 文档**；用户同意才发。
- 发布文档：<https://storehub.sg.larksuite.com/docx/J4FZdMRwcoamBfxLlNalSG3QgPg>
- 怎么发：在文档**最底部**的「🗓️ What's new」可折叠 h1 区，**按时间线新增一条版本条目**
  （新增一个 `<h2>vX.Y.Z · YYYY-MM-DD</h2>` + 要点），最新版放在该区顶部；
  并更新「⬇️ Download」区的 DMG 附件（`docs +media-insert`）。
- What's new 永远保持在文档**最后**（会越来越长，不能挤占上文）。

## 提交前的构建 / 自测门禁
- 依次跑：`cargo fmt --check` → `cargo clippy -- -D warnings` → `cargo test`
- CI（ubuntu）跑同样四步 + `cargo build --release`；clippy 用最新 stable，留意新 lint。

## 关键约束（别回退）
- 端口固定 `9100`（JetDirect/RAW 标准）；多开靠 `--bind <ip>:9100` 绑不同 IP，每实例一个 IP。
- **默认（无 `--bind`）绑探测到的 LAN IP，不是 `0.0.0.0` 通配**（仅离线探测不到才退回通配）。
  通配是"兜底接收者"：某台具体 IP 实例关闭后，发往它 IP 的连接会掉回通配那台 → 打印跑偏。
  绑具体 IP 后，关掉的实例 IP 直接拒连，不跑偏。**别改回 `0.0.0.0`。**
- 加同网段别名 IP **必须**用 `ifconfig <if> alias <ip> netmask 255.255.255.255`（/32）。
  写成位置参数（`... <ip> 255.255.255.0`）会被 macOS 当成 broadcast，netmask 仍是 /24，
  别名将**不可达**（连本机都连不上）。
- 「＋ New printer」子实例带 `--owns-alias`，关闭时（`on_exit`）删除自己加的别名，
  使关掉的打印机 IP 彻底消失；**只删自己建的别名，绝不删回环和主 LAN IP**。
- 必须保持 universal：Intel `x86_64` + Apple Silicon `arm64`。

## 语言
- 代码注释用英文；中文回答与中文文档。
- 例外：`packaging/README-team.txt` 面向（英文阅读的）门店/团队用户，**用英文**编写。
