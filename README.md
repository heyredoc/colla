# colla

[English](README.en.md)

一個終端機畫面，管理你所有的 coding agent。誰做完了、誰在等你回答，一眼看得到，用滑鼠點一下就能回答、看改動、合併。

一個人就能用。部門的 Linux 電腦裝上 hub 之後，還可以聊天、看看板，請同事的 agent 幫忙。做事的人出額度，派工的人提供專案和 skill。

名字取自 collaborate（合作），也是 colleague（同事）加上 agent。

![五種配色](docs/themes.png)

## 先玩玩看

不需要安裝，也不需要任何帳號：

```sh
./colla demo                          # 終端機畫面
./colla demo --web 127.0.0.1:8787     # 同時開網頁，點右下角的 [網頁] 取得登入連結
```

兩個模擬的 agent 會真的改一個小專案，停下來問你問題，再讓你比較、合併。同事是虛構的，hub、看板、核准和網頁都是真的。

## 一個人用

把 `colla` 放到 `PATH` 找得到的地方，例如 `~/.local/bin`，然後：

```sh
cd 你的專案
colla
```

第一次打開會先選語言、配色和一隻動物。之後按 `[開工]`，寫下要做的事，選一個或好幾個 agent。

- **認得的 agent**：Claude Code、Codex、Cursor、Grok Build（Cursor 改名之後的指令 `grok`）、OpenCode、Gemini、Copilot、Amp、Aider。裝好的會自動出現，其他的可以寫在設定檔。
- **同一件事交給好幾個 agent**：每個都在自己的 git worktree 裡做，互不影響，做完之後並排比較，挑一份合併。
- **總覽**：每一格是一個 agent 的即時畫面。變成黃色就是在等你，它的選項會變成按鈕，點下去就回答了。
- **看改動**：彩色的 diff。點其中一行可以對它留言，它會收到檔名和那一行。合併有衝突時會還原，再點一下就請它解決。
- **額度用完**：畫面會標出來。有 hub 的話，可以把做到一半的工作連同改動交給同事的 agent 接手。
- **看剩餘量**：按 `Ctrl+B` 再按空白鍵，搜尋「剩餘量」。它會打開你的 CLI，用官方的指令顯示你自己的用量，不需要管理員金鑰。用公司信箱登入的帳號也一樣。Cursor、Grok Build、Claude Code、Codex、Gemini 和 Copilot 可以用。
- 關掉 colla 或登出之後，agent 會繼續工作。下次打開 `colla` 就接回去。

也能用指令，方便寫腳本：

```sh
colla start claude,codex "修 UART 的 timeout"   # 各做一份，印出編號
colla ls                                       # 狀態，--json 給程式讀
colla wait 1 2 && colla diff 1                 # 等它們停下來，再看改動
colla merge 1
colla doctor                                   # 檢查環境，說明怎麼修
```

想讓 agent 自己也會用 colla，執行 `colla skill --install`。Claude Code 的使用者可以再把 `colla hooks` 印出來的內容合併到 `~/.claude/settings.json`，狀態會更準。

## 語言與配色

按 `Ctrl+B` 再按 `t`，或點左上角的 `≡` 搜尋「配色」。點了馬上換，正在執行的 agent 也會跟著換成深色或淺色。

- **語言**：中文、English。第一次使用時跟著系統的語言。只想換這一次的話，在指令前面加 `COLLA_LANG=en`。
- **配色**：黑底、白底、深綠、深藍、深灰，或跟著終端機原本的顏色。

網頁也有同樣的選擇，在頁面最下面。給辦公室螢幕用的網址可以直接指定，例如 `/wall?lang=zh-TW&theme=blue`。

## 部門一起用

### 安裝（管理員，一次）

需要 Podman 4 以上、git、acl。執行檔支援 glibc 2.17 以上的 x86-64 Linux。

```sh
sudo ./deploy/install.sh --dept 韌體部 --admin louis,amy --lang zh-TW
sudo usermod -aG colla amy            # 每位成員都要，加完要重新登入
colla admin repo uart-fw amy ben      # 誰能用哪個 repo，派工雙方都要在名單裡
```

- `--admin` 用逗號分開，建議至少兩位，有人請假時另一位還能處理。
- `--lang` 是還沒選過語言的人預設看到的語言，每個人都能自己改。
- 網頁預設開在 `https://這台電腦:8443`，使用自簽憑證。要換成公司的憑證，在 `/etc/colla/hub.env` 加上 `--cert 檔案 --key 檔案`，再執行 `systemctl restart colla-hub`。
- 安裝時加 `--wall`，會多一個不用登入的 `/wall`，給辦公室的螢幕使用。上面只有動物、工作編號和狀態，沒有名字和內容。
- 每個人用自己的登入就能看自己的剩餘量。要在網頁上顯示、並加總全部門的 Cursor 用量，才需要金鑰：安裝時加 `--usage-key 檔案`（Cursor 的 Admin API 金鑰，請用唯讀權限），再用 `colla admin email amy amy@公司` 對應帳號。
- 其他設定寫在 `/etc/colla/config.toml`，每一項都有說明。
- 要更改上面的選項，再執行一次 `install.sh`，只寫要換掉的就好，例如 `sudo ./deploy/install.sh --admin louis,ben`。

### 升級

用新版執行一次 `sudo ./deploy/install.sh`，不用寫選項，設定和資料都會保留。接著每個人執行一次 `colla stop` 再打開，就會換成新版。正在執行的 agent 會先結束，打開後可以接續對話。

### 要替同事執行工作的人

```sh
colla setup                           # 建立沙箱映像，需要幾分鐘
colla check                           # 測試隔離，會用掉約 2 次簡短對話
```

`colla check` 會用你真正的 CLI，確認別人派來的工作讀不到你的登入檔。沒通過之前，別人派來的工作不會自動執行，要改檔的也不能接。

替同事執行可以用 Cursor、Grok Build 或 OpenCode。同時裝了好幾個時，用 `colla check opencode` 這樣指定，通過之後就用它。CLI 更新後，派工仍然使用通過測試的那一版，要換新版就再執行一次。

OpenCode 用的是你自己設定的模型。沙箱只會拿到這一次用到的那個供應商的憑證，也只放行它的主機。

### 派工

要派出去的專案先登記一次：在「大家」點自己，再點 `[登記專案]`。也可以用指令 `colla share project uart-fw ~/uart-fw`。之後點 `[派工]`，或在頻道裡打 `/ask @amy 問題`、`/do @amy 工作`。

- **指定的人、只提問**：直接執行，專案是唯讀的，答案貼回頻道。
- **指定的人、要改檔**：他同意之後才開始。
- **捐贈池 `@pool`**：不用等同意，由開放中、剩餘件數最多的人執行。
- 改檔的結果會變成你 repo 裡新的 branch `colla/編號`。你正在改的檔案不會被動到。
- 一件工作可以附上自己的 skill，也可以借用對方公開的。借用的只能用，看不到內容。
- 交給對方的是最後一次 commit 加上還沒 commit 的修改。沒有被 git 追蹤的檔案不會交出去。

```sh
colla ask @amy "RX timeout 在哪裡設定？" -p uart-fw --wait
colla do @pool "把鮑率改成參數" -p uart-fw -s misra-check
colla jobs                            # 列出工作，colla show 18 看其中一件
colla approve 18                      # 或 colla decline 18 原因
colla donate 5 --from 19 --to 8       # 每週捐 5 件，晚上七點到早上八點
```

### 網頁

![網頁的五種配色](docs/web.png)

登入連結只能用一次，在畫面上點 `[網頁]` 取得。網頁只能看，不能派工或核准。自己的用量只有自己看得到，其他人看到的是全部門的總數。

## 滑鼠與鍵盤

每一件事都能用滑鼠完成。`[按鈕]`、綠色的字和有底線的字都可以點。

- 拖曳或連點兩下選字，放開就複製，折行的句子會接回一行。右鍵貼上。
- 貼不出來代表終端機不支援，改成按住 Shift 再拖曳（iTerm2 是 Option），用終端機自己的選字。
- 窗格裡的程式自己會用滑鼠時，滑鼠會直接交給它。
- 不想讓 colla 接管滑鼠，在設定檔的 `[ui]` 寫 `mouse = false`。

習慣鍵盤的話，先按 `Ctrl+B`，放開後再按：

| 按鍵 | 作用 |
| --- | --- |
| 空白鍵 | 找指令，不用記其他按鍵 |
| `c` | 開工 |
| `v` | 看改動、合併 |
| `n`／`p` | 下一個／上一個 agent |
| `x`／`,` | 收掉目前的 agent／改名 |
| `z` | 放大 agent 的畫面 |
| `[` | 往回看輸出 |
| `1`–`6` | 換頁，照上面頁籤的順序 |
| `t` | 語言與配色 |
| `d`／`w` | 派工／網頁登入連結 |
| `q` | 離開，agent 會繼續工作 |
| `?` | 完整說明 |

個人的設定寫在 `~/.config/colla/config.toml`，可以寫的項目和 `deploy/config.example.toml` 一樣。colla 會直接問終端機支不支援全彩，不支援就用 256 色。判斷錯的話，用 `COLLA_COLOR=truecolor` 或 `COLLA_COLOR=256` 指定。

## 小動物

26 種，圍巾有 6 種顏色。牠的動作就是你的狀態：打字是在忙、驚嘆號是有事等你、睡覺是不在。點一下可以摸牠。在「大家」那一頁點一個人，就能摸摸、給點心或打招呼。網頁上還可以把牠抓起來。不想看到牠走動，在 `[ui]` 寫 `quiet = true`。

## 安全

- **身分**由 Linux 帳號決定，沒有共用帳號，也沒有另外的密碼。
- **派來的工作在沙箱裡執行**：rootless Podman、沒有網路介面、看不到家目錄。唯一的出口是一個只放行白名單主機的轉送程式。
- **登入檔**只在 CLI 啟動時短暫放進沙箱，CLI 一開始輸出就刪掉，之後才會執行派工內容的指令。其他行程也讀不到 CLI 的記憶體。`colla check` 會實際試著偷，偷不到才算通過。
- **專案裡的設定不能放寬沙箱**：repo 裡會影響 agent 的設定、hook、外掛和 MCP 都會被遮住。結果裡如果出現登入檔的內容，會直接擋下。
- **hub 不存程式碼、skill 和憑證**。它只有訊息、工作標題、工作內容和進度，90 天後刪除。所有頻道和看板標題對全部門公開；完整的工作內容只給派工者和執行者。
- **最後決定權在執行者的電腦上**。就算 hub 出錯，沒有本人同意的改檔工作也不會執行。
- 在 colla 裡執行的 agent，用 `colla` 指令替你核准、回答、合併或丟掉改動時，會被拒絕。

擋不住的事：

- 有 root 權限的人可以看到一切。
- agent 的回答會貼到頻道。不要派「把整份程式碼貼出來」這種工作。
- 執行者的 agent 必須把內容送到它的模型服務才能工作，這和平常使用時相同。

## 測試到什麼程度

開發時用的是真正的 Claude Code、Codex、Grok Build 和 OpenCode 程式，但是沒有任何一家的帳號，模型是在本機用替身伺服器回應的。所以畫面判斷、回答問題、沙箱和隔離測試都跑過真的程式，實際登入和額度用完的訊息則是照文件和程式裡的文字做的。Cursor 的舊指令 `cursor-agent` 只用相同格式的假程式測過。

因此接派工之前，每個人都要先跑 `colla check`。

## 目前做不到

- 派工不支援 git submodule、Git LFS 和 MCP。
- 只支援一台電腦，大家都要在同一台 Linux 上。
- 部門映像要自己加上交叉編譯器：放在 `/srv/tools`，或在設定檔換掉 `image`。

## 從原始碼建置

需要 Rust 1.89 以上與 C 編譯器。

```sh
cargo test
cargo build --release
```

`src/hub` 是中央服務，`src/node` 是每個人自己的常駐程式，`src/tui` 是畫面，`web/` 是網頁。

- **加一種語言**：複製 `assets/lang/en.po`，翻譯每一個 `msgstr`（可以用 Poedit），再到 `src/lang.rs` 加上那個語言。終端機、指令、通知和網頁都用這一份。`cargo test` 會指出漏翻的句子。
- **改配色**：終端機在 `src/tui/theme.rs`，網頁在 `web/app.css`。測試會檢查終端機裡每一種字的對比夠不夠。
- **加一隻動物**：`assets/sprites.txt` 是所有點陣圖，用文字編輯器就能改，格式寫在檔案開頭。終端機和網頁共用這一份。
- **讓別的 CLI 也能替同事執行**：在 `src/node/cli/` 加一個檔案，照 `opencode.rs` 的寫法。

## 字型

網頁使用[縫合像素字體](https://github.com/TakWolf/fusion-pixel-font)，以 SIL Open Font License 1.1 授權，全文在 `web/FONT-LICENSE.txt`。
