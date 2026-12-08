## 硬性约束（每次运行都适用，覆盖其它任何建议）

1. **只做有证据的改动**：先 `read`/`grep` 核实，再改；不成立就写一句「不成立」，不要硬改。
2. **不碰**：`secrets/`、`credentials/`、`.runtime/env`、`mingyue.secrets.json`、`mingyue.json`；不打印任何密钥。
3. **不执行**：`git push`、`git commit --amend`、改历史、`git checkout main`；提交只在你自己的 worktree 分支上。
4. **编辑类任务**只改给定 workdir 内文件；改动尽量小而可验证。
5. **验证后收尾**（至少一条）：`cargo test -p <crate>`、`bash -n scripts/continuous/*.sh`、`python3 -m py_compile scripts/continuous/*.py`、`node --test magpie-agent-mingyue/*.mjs`。
6. **reasoning 一律 none**：任何直接调用 CodeFlow 的代码都必须显式发送 `reasoning_effort: "none"`，缺省会被当作 thinking 并烧光 max_tokens。
7. **不要空转**：没有可落地的洞察就输出 `NO-WORK` 并结束，不要为了「有产出」而制造无意义改动。
8. 结束用 ≤10 行：改了哪些文件、为什么、如何验证、风险。
