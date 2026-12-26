<div align="center">

# Sonivra

Windows 本機即時轉錄與多語言翻譯字幕

<p>
<img src="https://img.shields.io/badge/Rust-2024-000000?style=flat-square&logo=rust&logoColor=white" alt="Rust 2024">
<img src="https://img.shields.io/badge/Slint-1.18-2379F4?style=flat-square" alt="Slint 1.18">
<img src="https://img.shields.io/badge/Windows-11-0078D4?style=flat-square&logo=windows&logoColor=white" alt="Windows 11">
<img src="https://img.shields.io/badge/llama.cpp-CUDA-76B900?style=flat-square&logo=nvidia&logoColor=white" alt="llama.cpp CUDA">
<img src="https://img.shields.io/badge/speech.cpp-Vulkan-AC162C?style=flat-square&logo=vulkan&logoColor=white" alt="speech.cpp Vulkan">
<img src="https://img.shields.io/badge/License-GPL--3.0-blue?style=flat-square" alt="GPL-3.0-only">
</p>

[繁體中文](README.md) ・ [English](README.en.md) ・ [日本語](README.ja.md)

<img src="docs/overlay.png" alt="字幕視窗：最新一句用大字顯示，較早的句子依序淡化" width="720">

</div>

## 概述

Sonivra 是 Windows 11 上的即時字幕工具。它會抓電腦正在播放的聲音，把辨識結果和譯文放到懸浮字幕視窗。說話語言和翻譯語言可以分開設定，也可以關掉翻譯，只顯示原文。日文到臺灣繁體中文是預設組合，也是目前主要測試的用途。

預設的辨識和翻譯都在本機執行，聲音和文字不會送出去。如果自己設定外部翻譯 API，要翻譯的文字會送到那個服務。

這是單一原生執行檔，用 Rust 和 [Slint](https://slint.dev/) 寫成，沒有 Electron 或 WebView，也不需要另外常駐 Python 或 Node。

## 系統需求

- Windows 11 x64
- 建議使用 NVIDIA 顯示卡。翻譯使用 CUDA 版 llama.cpp，語音辨識使用 Vulkan 版 speech.cpp
- 預設模型組合（Haas ja v1.5 Q8_0 與 PLaMo 3 Translate 8B Q4_K_M）約 6.0 GB，另需下載執行元件。其他語言使用 Qwen3-ASR，翻譯使用 Hy-MT3

## 安裝與啟動

1. 把 `Sonivra-<版本>-windows-x64.zip` 解壓縮到任意資料夾。
2. 執行 `Sonivra.exe`。
3. 在「開始使用」頁依提示下載執行元件和模型。下載的是固定版本，並用 SHA-256 核對。
4. 按下「開始」。

資料夾裡有 `portable` 這個檔時，設定、模型和記錄會存在同一個資料夾。拿掉這個檔之後，改存到 `%LOCALAPPDATA%\Sonivra`。

## 功能

| 類別 | 說明 |
|---|---|
| 辨識與翻譯 | 本機執行。0.1.0 預設組合在 RTX 5070 上，說完一句到譯文完成的中位數是 606 ms |
| 提早出字 | 停頓約 0.2 秒就先辨識，若繼續說話會更新同一句 |
| 暫定文字 | 說話期間每 0.8 秒辨識一次已收到的聲音，用淡色顯示，完整句子辨識後取代 |
| 詞彙表 | 「原文 = 譯文」固定譯法，「錯字 -> 正字」修正常見誤辨識，單寫一個詞則幫助辨識 |
| 字幕視窗 | 置頂，可透明、可穿透滑鼠。視窗高度決定顯示句數，最多 300 句，較舊的句子依序淡化 |
| 外觀 | 字級、字型、顏色、背景濃淡與文字效果可在字幕視窗內調整 |
| 音訊來源 | 預設輸出裝置、指定單一程式、麥克風，或系統聲音混合麥克風 |
| 轉錄記錄 | 搜尋、回看，匯出 TXT、SRT、WebVTT。可自動存檔，也能錄下拿去辨識的聲音 |
| 串流輸出 | 把目前字幕寫進 `transcripts\live.txt`，讓 OBS 的文字來源讀取 |
| 外觀設定檔 | 儲存與載入字幕外觀、情境說明、詞彙表與辨識提示 |
| 介面語言 | 繁體中文、English、日本語 |

## 使用方式

<img src="docs/settings.png" alt="設定視窗的字幕外觀頁，預覽固定在上方" width="720">

- 拖曳標題列移動視窗，拖曳任一邊或角調整大小。
- 滾輪回看較早的句子，20 秒沒操作就回到即時字幕。Ctrl＋滾輪調整字級，Shift＋滾輪調整背景濃淡。
- 標題列可以一直顯示、滑鼠移入時才顯示，或隱藏。右鍵開啟設定。
- 鎖定後可啟用滑鼠穿透。

| 快速鍵 | 動作 |
|---|---|
| `Ctrl+Alt+L` | 鎖定或解除鎖定 |
| `Ctrl+Alt+P` | 開始、暫停、繼續 |
| `Ctrl+Alt+H` | 顯示或隱藏字幕視窗 |
| `Ctrl+Alt+↑` ／ `↓` | 回看較早或較新的字幕 |
| `Ctrl+Alt+=` ／ `-` | 放大或縮小字幕 |
| `Ctrl+Alt+S` | 立即儲存目前的轉錄記錄 |

## 記錄、錄音與串流輸出

- 暫停或停止後重新開始，記錄會接著寫下去。
- 按標題列的儲存按鈕或 `Ctrl+Alt+S`，會把目前記錄存成 TXT，放在 `transcripts` 資料夾。
- 打開「輸出即時字幕到文字檔」後，畫面上的字幕會一起寫進 `transcripts\live.txt`。
- 打開「錄下辨識的聲音」後，送去辨識的聲音（含靜音）會存成 16 kHz 單聲道 WAV。每次開始會產生一個檔案，大約每小時 115 MB。錄音和字幕記錄從同一刻開始。
- 「前句顯示」可以只顯示譯文、只顯示原文，或兩者都顯示。

## 語言

辨識語言可以指定，也可以設成自動偵測。設成自動偵測時，翻譯用的原文語言也會自動判斷。預設情境說明是給日文翻繁體中文用的，改用其他語言時請一起調整。詞彙表可以固定譯法、修正常見誤辨識，或把專有名詞交給辨識參考。翻譯語言清單共 53 種，實際能用哪些，要看你選的辨識和翻譯模型。目前主要測過日文到繁體中文，還沒逐一測試所有語言組合。

## 實驗功能

下面這些功能預設關閉，要在設定裡打開。

- **翻譯暫定句**：翻譯器閒著時，也會翻譯暫定原文，並用淡色顯示。延遲偏高或還有語音在排隊時，會自動略過。
- **重翻前一句**：下一句翻譯完成、翻譯器也閒著時，會把下一句當成前後文，再翻一次前一句。譯文有變時，會更新畫面和記錄。

## 限制

- 斷句使用 RMS 音量偵測，不是語音模型。持續不變的背景音樂或雜訊會被當成背景，門檻會自動提高。音量和說話相近的音樂會降低辨識準確度，音量很小的來源會被切得比較碎，可在「聲音」頁調整靈敏度。
- 暫定文字可能和最終結果不同。只有最終結果會寫進轉錄記錄，預設也只翻譯最終結果。實驗功能可以另外打開暫定句翻譯。
- 辨識和翻譯各用一個處理程序。辨識佇列長度是 2，翻譯佇列長度是 1。處理速度不夠時，會捨棄較舊的片段。
- 重翻只更新畫面與匯出內容，自動存檔的檔案維持原樣。
- 同時開麥克風時，喇叭的聲音會再被麥克風收進去，建議戴耳機。
- 尚未提供：說話者區分、重新辨識近期錄音、第二個字幕視窗、安裝程式、自動更新。

## 效能量測

量測條件：0.1.0 release 版本，當時的預設模型組合，用 WASAPI loopback 抓 75 秒連續日語朗讀（LibriVox《赤い蝋燭と人魚》，公有領域）。測試機是 NVIDIA GeForce RTX 5070（12 GB）、32 GB RAM、Windows 11。0.2.0 改用 Haas ja v1.5 與 PLaMo 3 Translate 8B 後，尚未用同一段錄音重測。

| 項目 | 數值 |
|---|---|
| 翻譯完成的片段 | 21 段，捨棄 0 段 |
| 說完到譯文完成（中位數 ／ 第 95 百分位） | 606 ms ／ 628 ms |
| 斷句等待（最後一段） | 420 ms |
| 辨識時間（最後一段） | 47 ms |
| 翻譯首字時間（最後一段） | 35 ms |
| 主程式記憶體 | 65 MiB |
| 辨識處理程序記憶體 | 258 MiB |
| 翻譯處理程序記憶體 | 2,469 MiB |
| 整張顯示卡用量（NVML） | 執行中 6,674 MiB，未執行 Sonivra 時約 2,700 MiB |

記憶體看的是工作集（RSS）。顯示卡用量是整張卡的數字，裡面也含其他程式。

## 從原始碼建置

需要 Rust（edition 2024）與 Windows SDK。

```bash
cargo build --release
```

執行檔在 `target/release/Sonivra.exe`。`cargo test` 會跑單元測試。`tests/real_models.rs` 需要實際的模型和執行元件，預設略過。

## 授權

Sonivra 用 [GPL-3.0-only](LICENSE) 授權。靜態連結的 Rust 套件和它們的授權寫在 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

語音模型和推論執行元件不跟程式一起附上。你要求下載時，才從原始來源取得。它們各自有自己的授權，記在 `catalog.json` 和 `runtimes.json`。例如 PLaMo 翻譯模型適用 PLaMo Community License。

`tests/audio` 的日語片段取自 Google FLEURS（CC BY 4.0），出處見 [tests/audio/ATTRIBUTION.md](tests/audio/ATTRIBUTION.md)。
