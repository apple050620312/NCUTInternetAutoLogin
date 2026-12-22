# OpenWrt 使用說明

## 安裝與設定

1. 依路由器版本下載 `NCUT-OpenWrt.apk`（25.12+）或 `NCUT-OpenWrt.ipk`（24.10 及更早）。
2. 25.12+ 請將 APK 上傳到路由器後，以 SSH 執行
   `apk add --allow-untrusted /tmp/NCUT-OpenWrt.apk`；24.10 及更早可在
   LuCI「系統 → 軟體」上傳 IPK。
3. 重新登入管理頁面，開啟「網路 → 校園網路」。
4. 填寫校園帳號與密碼，開啟「自動重新連線」，儲存並套用。

頁面可以查看連線狀態與立即登入。預設每 15 秒使用 Cloudflare 的 HTTPS DNS API 檢查連線。
等待網路連線時維持原本的檢查間隔；登入未完成時會逐步延長重試時間，最長 5 分鐘，恢復後回到設定的間隔。路由器重新開機後會繼續自動連線。

連線檢查失敗時，程式會先向「校園入口網址」指定的閘道或上次驗證的閘道取得新登入表單。
入口未設定或暫時無法取得有效表單時，才使用 `http://www.gstatic.com/generate_204` 探索校園入口。
手動指定的閘道優先使用，登入請求僅送往該閘道。

「校園入口網址」留空時，程式會將驗證後的入口協定、主機與通訊埠存入 `/etc/ncut-autologin.gateway`。
LuCI 會在欄位中顯示自動取得的網址，重新開機後仍可用於斷線重連。手動填寫入口網址並啟用自動重新連線
後，程式預設每 30 分鐘在線續登。「在線續登間隔」可依網段調整，填 0 可停用續登。
續登確認後，`logread -e ncut-autologin` 會顯示 `renewed`。

安裝時如果提示缺少套件，請先安裝 `curl`、`ca-bundle` 與 `jsonfilter`。
`.apk` 安裝包適用於 OpenWrt 25.12 及之後使用 `apk` 的版本。自製套件不在
官方信任金鑰內，因此必須使用 `--allow-untrusted`；這是 OpenWrt apk 的安全要求。

OpenWrt 24.10 或更早版本使用 `opkg` 與 `.ipk`，請安裝對應的 `.ipk`。

## 沒有網頁管理介面的路由器

在 `/etc/config/ncut-autologin` 設定 `enabled '1'`、`username`、`password`
與 `interval`。可用 `portal_url` 指定閘道網址，並用 `renewal_minutes` 設定續登間隔。
完成設定後執行下列指令。

```sh
chmod 600 /etc/config/ncut-autologin
/etc/init.d/ncut-autologin enable
/etc/init.d/ncut-autologin restart
```

```sh
ncut-autologin check       # 查看目前連線
ncut-autologin login       # 立即登入
ncut-autologin gateway     # 查看自動取得的校園入口
logread -e ncut-autologin   # 查看紀錄
```

本地安裝：將此目錄複製至路由器，以 root 執行 `sh install.sh`；此方式同時適用
使用 `opkg` 或 `apk` 的版本，也不需要套件管理器驗證套件簽章。

## 更新與移除

更新安裝包時會保留帳號設定。從舊版換到新版前，請停用舊服務
`/etc/init.d/ncut_autologin`，避免重複登入。

移除前先關閉自動連線，再從「系統 → 軟體」解除安裝。
需要清除帳號密碼時，刪除 `/etc/config/ncut-autologin`。自動取得的入口網址可從
`/etc/ncut-autologin.gateway` 清除。

[開發與建置](../docs/DEVELOPMENT.md)
