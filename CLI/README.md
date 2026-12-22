# 終端機版本

適用於僅有命令列的 Windows、Linux、macOS 裝置。
執行檔可以從 GitHub Actions 的 `cli-*` artifact 取得。

將 `NCUT_USERNAME` 與 `NCUT_PASSWORD` 設定為校園帳號密碼，再執行：

```sh
ncut check                # 查看目前連線
ncut login                # 立即登入
ncut run --interval 15    # 每 15 秒自動檢查與重連
```

密碼不接受命令列參數。`run` 可以用 Ctrl+C 結束，Linux 也接受 SIGTERM。
狀態變化時才會印出紀錄，避免持續洗版。
登入被拒時，`run` 會逐步延長重試時間，最長 5 分鐘。

終端機版使用 Cloudflare DNS-over-HTTPS 檢查外網，並保存自動找到的校園入口。需要登入時會優先使用已存入口，入口空白或無法使用時才透過 gstatic 探測。可設 `NCUT_PORTAL_URL` 或傳入 `--portal-url` 指定手動入口。

自動取得的網址存於使用者狀態目錄中的 `ncut-autologin/portal-url`。systemd 常駐服務使用 `StateDirectory`。

結束代碼：0 表示成功，2 表示尚未連線，1 表示設定或操作失敗。

Linux 開機常駐可使用本目錄的 `ncut.service`。
[開發、建置與服務設定](../docs/DEVELOPMENT.md)
