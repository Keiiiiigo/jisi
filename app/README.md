# 集思 · 开发说明

基于 `Tauri 2 + React + TypeScript` 的桌面工作台。React 首页通过 Tauri commands/state 连接 D2 SQLite 任务/分类服务与 D3 任务详情可靠保存；知识库页面连接 v4 本地知识卡权威服务。生产首启不导入任务或知识卡样例；Agent 控制面只通过同一应用二进制的本机 stdio MCP 按需启动，不连接 Obsidian/Vault。

## 本地开发

前置要求：

- macOS。
- `node` 与 `npm` 可从当前 shell 的 `PATH` 访问。
- Tauri CLI 由 `app/node_modules` 提供，不需要也不应全局安装。
- Rust 工具链按下方项目级规则自动解析，不需要手工修改 `PATH`。

```bash
npm install
npm run typecheck
npm test
npm run build
```

前端验证不依赖 Rust。原生壳构建和开发启动分别使用：

```bash
npm run tauri:build
npm run dev
```

`npm run dev` 会自动合并 `src-tauri/tauri.dev.conf.json`，使用独立 identifier `com.jisi.workbench.dev`，读写的是独立的开发数据目录，不会打开正式安装包的真实 App Data。

Rust 数据层的格式、检查与测试统一走项目工具链 wrapper：

```bash
./scripts/cargo.sh fmt --check
./scripts/cargo.sh check --locked
./scripts/cargo.sh test --locked
```

SQLite 自动化测试只使用测试 harness 新建的临时目录与合成数据，不读取真实 App Data、用户任务或 Vault。D2 命令去重使用持久 receipt；D3 任务详情与 v4 知识卡显式保存都支持 durable draft、聚合事务、CAS 与重启对账。

### Rust 工具链解析

`scripts/tauri.sh` 按以下顺序寻找同时可执行的 `cargo` 与 `rustc`：

1. 当前 shell 的标准 `PATH`。
2. `WORKBENCH_TOOLCHAIN_ROOT` 指定的项目隔离工具链。
3. `app/.tooling/`。
4. 当前仓库已有的隔离实验工具链（仅用于本仓库过渡，不是新 clone 的隐含前置）。

项目工具链目录统一采用以下布局：

```text
<toolchain-root>/
├── cargo/
│   └── bin/
│       ├── cargo
│       └── rustc
└── rustup/
```

推荐将正式项目工具链放在 `app/.tooling/`；该目录已被 Git 忽略。也可以在单次命令中显式指定另一个项目内目录：

```bash
WORKBENCH_TOOLCHAIN_ROOT=/path/to/project-toolchain npm run tauri:build
```

若以上位置均不可用，wrapper 会以退出码 `2` 停止，并只提示这个项目级准备动作；不会尝试全局安装或修改系统配置。

## 打包

默认配置打出来的应用叫「集思」。想换成自己的名字，写一份只覆盖 `productName` 和窗口标题的配置，打包时加 `--config <配置文件>`。

不要改 `identifier`：它决定数据存在哪个目录，改了等于换一份空数据。
