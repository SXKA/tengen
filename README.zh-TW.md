# Tengen

[![CI](https://github.com/SXKA/tengen/actions/workflows/ci.yml/badge.svg)](https://github.com/SXKA/tengen/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/授權-GPLv3-blue.svg)](LICENSE)
[![English](https://img.shields.io/badge/lang-English-red.svg)](README.md)

Tengen 是用 Rust 寫的五子棋與連珠引擎。它可以編譯成 WebAssembly 在瀏覽器裡下，也能以
`pbrain-tengen` 的形式在 Piskvork 等 [Gomocup](https://gomocup.org/) 對戰平台上使用。

天元是棋盤正中央的點，多數對局從這裡開始。

## 開始下棋

- **瀏覽器**：打開 [tengen-bice.vercel.app](https://tengen-bice.vercel.app)。引擎在你的瀏覽器（Web Worker）裡運算，不會把棋局送到伺服器。
- **看引擎對戰**：網站的「觀戰」模式讓兩個引擎對下，每個引擎都在你瀏覽器裡各自的 Worker 執行：Tengen、
  [Rapfi](https://github.com/dhbloo/rapfi)（可用 NNUE，選用時才下載；或傳統估值）、郝天一的
  [SlowRenju](https://github.com/wind23/SlowRenju)，以及 [Piskvork](https://github.com/plastovicka/Piskvork) 內建、
  Petr Laštovička 的 Pela。兩種模式都可以在棋子上顯示手序。
- **Piskvork 等 Gomocup 平台**：到 [Releases](https://github.com/SXKA/tengen/releases/latest) 下載對應系統的
  `pbrain-tengen`，加入成 brain 即可。支援 5×5 到 20×20 的棋盤，以及 Piskvork 協定的所有規則。

## 規則

| `INFO rule` | 規則 | 勝利條件 |
| --- | --- | --- |
| 0 | 自由 | 五子或以上連線 |
| 1 | 標準 | 剛好五子；長連不算 |
| 4 | 連珠 | 黑棋剛好五子，且不能下長連、四四、三三（禁手）；白棋五子以上 |
| 8 | 自由 Caro | 六子以上，或兩端沒有都被棋子擋住的五子 |
| 9 | Caro（Gomocup） | 剛好五子，且兩端沒有都被棋子擋住；棋盤邊緣不算擋 |

規則數字再加 2（連續對局）也支援：裁判標成不屬於任何一方的子（`BOARD` 的第 3 種）會同時擋住雙方。brain 也會回應 swap2
開局的 `SWAP2BOARD`。

勝利條件和連珠禁手都在 CI 裡用數千個隨機局面與 [Gomocup 官方裁判程式](https://github.com/Gomocup/GomocupJudge) 逐點比對。

## 運作方式

設計參考頂尖的傳統五子棋引擎，特別是 [Rapfi](https://github.com/dhbloo/rapfi)，但不使用神經網路：

- **位元棋盤**：每種顏色、每個方向、每一條線各用一個位元遮罩表示，任一格周圍的窗口只需一次位移。
- **棋型表**：2¹⁸ 項的查表判斷每個 9 格窗口的單線棋型（活三、衝四等）。其他規則要多看一格，才分得出五連與長連、
  以及 Caro 裡的棋子和棋盤邊緣，所以每種規則、每種顏色各有一張 2²⁰ 項的表。每個空格為黑白雙方各用 16 位元儲存四個方向的棋型，
  每個方向占 4 位元。引擎用這個索引查出與方向順序無關的組合編碼，並快取該編碼和組合類別（四三、雙三等）。
  落子時只更新那四條線上的格子。
- **連珠**：長連和四四直接從表裡讀出。三三要兩個三都能用「本身不是禁手」的一手變成活四才算禁手，這點用實際試下、遞迴檢查。
  黑棋絕不下禁手；白棋的衝四若只能擋在禁手上，白棋就贏。
- **線性估值**：每個空格依組合編碼提供分數，再加上「雙方各有哪些先手」的威脅項。表分成開局與後盤兩張，依盤上子數漸變
  （tapered evaluation）。權重用自我對弈的勝負做邏輯迴歸擬合（Texel tuning），是量出來的而不是猜的。
- **學出來的著法排序**：依「這手建立了什麼、擋掉了什麼」的組合編碼給分，分數擬合自我對弈實際下的著法。
- **搜尋**：迭代加深的主要變例搜尋（PVS）、期望窗口、無鎖同形表；能找出連續衝四勝（VCF）的威脅空間靜態搜尋；對活三的
  防守點逐一試下驗證；強制應手延伸；反向無益剪枝、razoring、後期著法剪枝與縮減、fail-high reduction。以 Lazy SMP 使用所有 CPU 核心，瀏覽器
  裡也一樣：額外的 Web Worker 透過共享的 WebAssembly 記憶體一起搜尋。

各部分的細節請看 [wiki](https://github.com/SXKA/tengen/wiki)。

## 建置

需要 Rust 1.97 以上。

```sh
cargo build --release -p tengen-piskvork   # 產生 target/release/pbrain-tengen
cargo test --workspace --release
target/release/pbrain-tengen bench         # 深度 7 的節點數與速度
```

網頁版需要 Node.js 22 與 `wasm32-unknown-unknown` 目標：

```sh
rustup target add wasm32-unknown-unknown
cd web
npm ci
npm run wasm   # 產生 src/engine/tengen.wasm
npm run dev
```

多執行緒版本（`tengen-mt.wasm`）還需要 `rust-src` 元件。部署到 Vercel 時把專案根目錄設成 `web`，建置腳本會安裝 Rust，
`vercel.json` 則送出共享記憶體所需的跨來源隔離標頭。

## 驗證修改

搜尋或估值的修改要能贏棋才會留下。`tengen-arena` 從隨機的均勢開局讓兩個 brain 對戰，每個開局交換先後各下一盤，
並以序貫機率比檢定（SPRT）決定何時停止：

```sh
cargo build --release -p tengen-arena
target/release/tengen-arena --new path/to/new/pbrain-tengen --base path/to/old/pbrain-tengen \
    --games 4000 --turn-ms 100 --sprt 0,10
```

GitHub Actions 的 **SPRT (parallel)** 比較指定分支和 `base`（預設 `master`）。建議用完整提交 SHA 固定基準。
`games` 是總局數上限，可填 2 到 16,000 的偶數。每批最多 800 局，同開局換色，分片共用種子並各自取得不同的配對編號。
整批完成後才合併歷來所有配對，計算累積 LLR。預設假設為 0 與 +5 Elo，兩種錯誤率各 5%，界線為 ±2.944。
越界即停止，達到上限仍未越界則結論未定。請以最後一批的判定為準，工作流程綠燈本身不代表 H1 通過。
缺少分片、對局錯誤或統計不符都會使測試失敗。建議優先跑完 SPRT 再安排 Rapfi 長時限對戰，以免占滿執行機器。
對 Rapfi 的固定局數測試仍會下完全部對局。

平行 SPRT 預設每方使用一個搜尋執行緒。把 `engine_threads` 設為 `2`，雙方就都用兩個執行緒，
每台執行機器每兩個可用 CPU 最多同時下一局。每個分片都會記錄雙方設定和並行局數，方便核對。
本機可用 `--engine-threads 2` 指定相同設定。

**Tune** 工作流程用 `tengen-tune`
在指定規則下產生自我對弈棋譜、擬合新的估值權重，並檢定它是否比現有權重強；每種規則可以有自己的權重
（`crates/engine/src/weights-規則.txt`，沒有就用自由規則的 `weights.txt`）。**Versus Rapfi** 工作流程會編譯
[Rapfi](https://github.com/dhbloo/rapfi)，分別用它的 NNUE 和傳統估值跟 Tengen 對下固定盤數，量出和最強開源引擎的差距。

只測傳統估值時，在 **Versus Rapfi** 選 `players=tengen`、`opponents=classical`。比較兩版時固定 `seed`、
開局庫、規則、盤數和時限，並將 `tengen_turn_ms` 留空，雙方即可在同一批開局使用相同時限。
對戰摘要會列出每方超過單手時限的次數，包含排程和通訊耗時。裁判有額外的容許時間，超過標稱時限的手數和超時判負的局數分開統計。

網站上的其他引擎由兩個手動工作流程編譯，結果推到一個分支等待 pull request：**Rapfi WASM** 用 Emscripten 編譯
Rapfi；**Classic engines WASM** 用 `engines/` 裡的相容層編譯原本只支援 Windows 的 Pela 與 SlowRenju。這個相容層
也能在本機測試：`sh engines/build.sh pela PISKVORK路徑 out native` 會產生講 Piskvork 協定的 `pbrain-pela`。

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
