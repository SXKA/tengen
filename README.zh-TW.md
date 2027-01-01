# Tengen

[![CI](https://github.com/SXKA/tengen/actions/workflows/ci.yml/badge.svg)](https://github.com/SXKA/tengen/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/授權-GPLv3-blue.svg)](LICENSE)

**[線上對弈](https://tengen-bice.vercel.app/) · [下載引擎](https://github.com/SXKA/tengen/releases/latest) · [技術文件](https://github.com/SXKA/tengen/wiki) · [English](README.md)**

Tengen 是用 Rust 撰寫的五子棋與連珠引擎，以傳統棋型估值和搜尋選擇著法。
同一套核心可透過 WebAssembly 在瀏覽器執行，也能透過 Piskvork 協定參加
[Gomocup](https://gomocup.org/) 對戰。天元是棋盤正中央的交叉點。

## 對弈與回看

- **對弈**可選 15×15 或 20×20 棋盤。滑鼠點一下落子，觸控螢幕點兩下確認。
  也能將焦點移到棋盤，用方向鍵選點、Enter 落子。搜尋在本機的 Web Worker 執行。
- **觀戰**可分別設定黑白雙方的思考時間。試試讓 Tengen 對上 Rapfi classical、SlowRenju 或 Pela。
  選單會依規則和裝置標示可用引擎。頁尾的「引擎版本」可查原始碼提交。
- **回看棋譜**可在輪到你、對局結束或觀戰暫停時使用。點選棋譜中的任一手，或在棋譜內用
  ←、→ 逐手瀏覽，Home 回到空盤，End 回到最新一手。回看會保留後續著法，悔棋才會撤回。
- **離線對弈**請下載對應作業系統的 `pbrain-tengen`，在 Piskvork 加入為 brain。
  原生引擎支援 5×5 到 20×20 的正方形棋盤。

## 規則

| `INFO rule` | 規則 | 勝利條件 |
| --- | --- | --- |
| 0 | 自由 | 五子或以上連線 |
| 1 | 標準 | 剛好五子，長連不算 |
| 4 | 連珠 | 黑棋剛好五子，且不能下長連、四四、三三（禁手），白棋五子以上 |
| 8 | 自由 Caro | 六子以上，或兩端沒有都被棋子擋住的五子 |
| 9 | Caro（Gomocup） | 剛好五子，且兩端沒有都被棋子擋住，棋盤邊緣不算擋 |

規則數字再加 2（連續對局）也支援：裁判標成不屬於任何一方的子（`BOARD` 的第 3 種）會同時擋住雙方。brain 也會回應 swap2
開局的 `SWAP2BOARD`。

勝利條件和連珠禁手都在 CI 裡用數千個隨機局面與 [Gomocup 官方裁判程式](https://github.com/Gomocup/GomocupJudge) 逐點比對。

## 從原始碼建置

### 原生引擎

使用 Rust 1.97 以上版本，在專案根目錄執行

```sh
cargo build --release -p tengen-piskvork
printf 'START 15\nABOUT\nEND\n' | target/release/pbrain-tengen
target/release/pbrain-tengen bench
cargo test --workspace --release
```

協定檢查會印出 `OK` 和引擎資訊。Windows 的執行檔位於 `target\release\pbrain-tengen.exe`。

一般 Cargo 建置預設產生通用版。要建置發行包內的執行檔，請在目標平台上使用 Rust 1.97.0 和 Python 3.11 以上版本。

```sh
# 僅 Linux x64 需要這一步
rustup component add llvm-tools-preview

# 所有發行平台
python3 -B scripts/build_native.py
```

請從 `target/native/<target>/` 選用一個執行檔。Windows 的檔名加上 `.exe`。

- `pbrain-tengen` 是通用版。不確定 CPU 支援哪些指令時，請選這個版本。
- `pbrain-tengen-bmi2` 提供給 Linux x64、Windows x64 與 Intel Mac。它可使用 BMI2 位元擷取指令查詢棋線。遇到不支援 BMI2 的 CPU，或這條指令較慢的舊款 AMD CPU，會自動改用通用查表方式。Apple 晶片的 Mac 只提供通用版。

Linux x64 的兩個版本各自使用 LLVM 的執行剖析導引最佳化（PGO）。每種規則都從空盤開始自弈，最多走 32 手，記錄程式各分支執行次數。腳本會檢查最佳化版本能否重現固定深度的搜尋結果。編譯器不讀取開局庫或比賽棋譜，每次建置都會重新收集執行資料並在完成後清除。

### 瀏覽器

需要 Node.js 22 和 rustup。建置腳本會安裝指定的 Rust 工具鏈、Wasm 編譯目標和
`rust-src`，再產生單執行緒與共享記憶體兩種模組。

```sh
cd web
npm ci
npm run wasm
npm run dev
```

修改 Rust 後請重新執行 `npm run wasm`。依序用 `npm run lint`、`npm test` 和 `npm run build`
檢查網頁。[Vite](web/vite.config.ts) 和 [Vercel](web/vercel.json) 都設有跨來源隔離標頭。
無法使用共享記憶體時，Tengen 會退回單執行緒。

執行 `npm run engines:check` 可比對 [Rapfi](web/public/engines/rapfi/NOTICE.md)、
模型庫、[SlowRenju 和 Pela](web/public/engines/classic/NOTICE.md) 的鎖定版本與上游預設分支。
檢查只會列出差異。若需更新，透過 [Rapfi](.github/workflows/rapfi-wasm.yml)
或 [Classic](.github/workflows/classic-wasm.yml) 工作流程建置，再送交審查。

## 引擎設計

1. [棋盤](crates/engine/src/board.rs) 用位元遮罩表示通過每個交叉點的四條線。
   落子時只更新受影響的棋型編碼與威脅數量。
2. [估值](crates/engine/src/eval.rs) 結合當前和前一手的棋型分數與雙方威脅。
   [內建權重](crates/engine/src/weights.txt)由 Rapfi 的自由規則傳統模型[轉換而來](scripts/rapfi_weights.py)。
   [著法生成](crates/engine/src/movegen.rs) 同時考慮一手棋建立和阻止的威脅。
3. [搜尋](crates/engine/src/search.rs) 採用迭代加深、主要變例搜尋、同形表和連續衝四搜尋（VCF）。
   可使用多執行緒時，Lazy SMP 讓各執行緒共用同形表。

## 驗證棋力改動

分別建置候選版和基準版，保留兩份執行檔。以下指令可在本機比較兩版棋力。

```sh
cargo build --release -p tengen-arena
target/release/tengen-arena --new path/to/new/pbrain-tengen --base path/to/old/pbrain-tengen \
  --games 4000 --turn-ms 100 --sprt 0,5
```

[平行 SPRT](.github/workflows/sprt-wide.yml) 對每個開局交換先後各下一局。
事先指定基準 SHA 和局數上限，每批最多 400 對，全部分片齊備才計算累積對數概似比。
在 0 與 +5 Elo、兩類錯誤率各 5% 的設定下，界線為 ±2.944。
請讀最後一批的 **verdict**。H1 支持修改，H0 否決修改，達到上限仍在界線之間則未定論。
缺少分片或對局出錯時，該次比較無效。

[Versus Rapfi](.github/workflows/versus.yml) 採固定局數。對 Rapfi 傳統估值版進行等時對戰時，
設 `players=tengen` 和 `opponents=classical`，留空 `tengen_turn_ms`。
比較版本時固定開局庫、種子、規則、執行緒與時限。
配對得分、超時處理與信賴區間請見[驗證指南](https://github.com/SXKA/tengen/wiki/Testing)。

## 目錄結構

| 路徑 | 內容 |
| --- | --- |
| `crates/engine` | 引擎函式庫：棋盤、棋型、估值、著法生成、搜尋 |
| `crates/piskvork` | `pbrain-tengen`，Gomocup 協定介面 |
| `crates/arena` | `tengen-arena`（對戰與 SPRT）與 `tengen-tune`（自我對弈與調參） |
| `crates/wasm` | WebAssembly 版本（單執行緒與多執行緒），提供純 C ABI |
| `web` | 網頁版：React，引擎跑在 Web Worker |
| `web/public/engines` | 觀戰用的其他引擎，由工作流程編譯，附來源說明 |
| `engines` | Pela 與 SlowRenju 在 Windows 以外編譯所需：協定前端、相容層、修補腳本 |

## 致謝

Tengen 的棋型分類、估值結構與搜尋技巧參考了 dhbloo 等人開發的 [Rapfi](https://github.com/dhbloo/rapfi)，程式碼為獨立實作。

## 授權

GPL-3.0-or-later，見 [LICENSE](LICENSE)。

網站另外提供其他引擎的編譯版本，各依其授權：Rapfi（GPL-3.0）與 [rapfi-networks](https://github.com/dhbloo/rapfi-networks)
的權重（CC0）、SlowRenju（GPL-3.0）、Pela（GPL）。`web/public/engines` 下每個資料夾都有 `NOTICE.md`，註明編譯所用的確切原始碼。
