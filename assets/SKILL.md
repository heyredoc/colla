---
name: colla
description: Run other coding agents on this computer (Claude Code, Codex, Grok Build, OpenCode, Gemini) and ask a coworker's agent for help, with the colla command. Use when the user wants a second agent on a task, several versions to compare, an answer from a named coworker's agent, or work handed to a coworker or the donation pool.
---

# colla

`colla` 管理這台電腦上的 agent，也能請同事的 agent 幫忙。兩種都會用掉額度，所以只在使用者要求時才使用。

## 這台電腦上的 agent

```sh
id=$(colla start codex "工作內容" --copy)   # 印出編號。--copy 在獨立的 git worktree 裡改
colla wait $id --timeout 1800               # 等它停下來
colla peek $id -n 80                        # 看最後幾行
colla diff $id                              # 看改了什麼
colla tell $id "還要補測試"                  # 再交代一件事，之後重新 wait
```

- 工作內容很長時，用 `colla start codex - < 檔案`。
- `colla start claude,codex "工作內容"` 會各做一份，每個編號印一行。
- `colla wait` 的結束代碼：0 是停下來了；3 是在等人回答，請告訴使用者它在問什麼；124 是時間到了，還沒做完。
- `colla ls --json` 列出所有 agent 的狀態。
- 用完之後執行 `colla close $id`，沒有合併的改動會留在 branch 上。

## 同事的 agent

```sh
colla ask @amy "問題" -p 專案 --wait         # 只回答，不改檔
colla do @amy "工作內容" -p 專案 --wait      # 改檔，要等對方同意
colla do @pool "工作內容" -p 專案 --wait     # 捐贈池，不用等同意
```

- `--wait` 等到完成，並印出結果。改檔的結果在 branch `colla/<編號>`，用 `colla diff '#<編號>'` 看。
- `colla jobs` 列出工作，`colla show <編號>` 看進度。
- `colla say <頻道> <內容>` 在頻道說話，整個部門都看得到。先給使用者看過內容再送出。

## 要由使用者本人決定的事

不要替使用者執行 `colla answer`、`colla merge`、`colla approve` 和 `colla close --drop`。這些是回答別的 agent 的問題、合併改動、同意別人使用他的額度與電腦，以及丟掉改動。需要時告訴使用者是哪一件，請他在 colla 的畫面上點。
