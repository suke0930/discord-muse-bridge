# Muse 側運用ガイド（導入から日常運用まで）

新しい席を1つ作り、Discord からの投稿で Muse が起きて返信し、次の投稿を待てるところまで確認する。最初に、ランタイムが `wait` の終了を受け口チャットに届けられることと、VM 外で定期実行を登録できることを確認する。

詳細：[Server の設定と DB](../server/README.md) / [Client の CLI](../client/README.md) / [常駐と復旧](daemon.md) / [配布と照合](release.md)

## 1. 前提と全体像

構成は4要素:

| 要素 | 置き場 | 役割 |
|---|---|---|
| Server (`muse-bridge-server`) | 常駐できる Linux ホスト | Discord Gateway・REST、分類、SQLite 台帳、送信 |
| Client (`muse-bridge-client`) | Muse の VM | Server へ WS 接続し、`wait` の exit で受け口を起こす。CLI を兼ねる |
| 受け口チャット | Muse のランタイム | ターン制の消費者。1席につき1つだけ（単一消費者） |
| 定期実行 | **VM の外**のエージェントランタイム（cron / フック） | `check`（60秒）と復旧ジョブ（標準120秒）。VM 交換でも残る場所に登録する |

導入前に揃えるもの:

- Discord の Bot アプリケーション（席ごとに1つ）。開発者ポータルで **Message Content Intent** を有効化し、Bot を対象サーバーへ招待する
- Server 用ホストと Muse の VM はそれぞれ Linux x86_64 または arm64（aarch64）。Server 用ホストでは systemd のユーザーサービス、VM では永続ホーム、`/proc`・pidfd・Unix ドメインソケットが使えること
- **同一タグ**の Server・Client 各2本と `SHA256SUMS` の計5点。空の `dist/` に置き、`(cd dist && sha256sum --check SHA256SUMS)` で4本すべてが `OK` になってから配置する（[取得と照合](release.md#取得と照合)）
- 受け口チャット1つ、バックグラウンド実行の終了を同じチャットへ届ける機能、VM の外のランタイムへの定期実行の登録手段
- 各種 ID（サーバー、Bot、チャンネル、人間、代理 Muse）は Discord の開発者モードでコピーして取得する

秘密の置き場:

- `DISCORD_TOKEN` は Server 側の `.env` のみ。Client には Discord トークンを置かない
- `BRIDGE_SECRET` は席ごとに生成し（`openssl rand -hex 32`）、Server と Client の `.env` で共有する。空白なしの可視 ASCII 32文字以上。Discord トークンの流用は禁止
- 秘密の読み込みは、Server と Client の `run` 直接起動では「環境変数が優先、なければ `.env`」。Client の `ensure` 経由では子の `BRIDGE_SECRET` 環境変数が除去され、席の `.env` が使われる。稼働中の `run` へ後から `ensure` を呼んでも環境変数の変更は反映されない
- 秘密・投稿本文・返信 nonce は、ログ・フック定義・起動引数に書かない

以下は新規の1席用。各ホストで席の所有者として作業し、配布物の `dist/` があるディレクトリから始める。同じ Bot の旧プロセスがあれば、先に引き継ぎと停止を済ませる。複数席では席ディレクトリ・待受・サービス名・起床先を分ける。Client と同じ OS ユーザーで任意のコマンドを実行できる相手は `read` で本文と返信権限を取得できるため、利用者を限定する。

## 2. 導入手順

### 2.1 Server

1. Bot に権限を与える: 対象チャンネル（と配下スレッド）で閲覧・履歴読み取り・送信・スレッドでの送信・リアクションの追加。非公開スレッドを扱う席では、対象スレッドへ Bot をあらかじめ招待する（権限の自動変更は行われない）
2. Server ホストでバイナリを配置し、席と `data/` を本人専用にする。`data/` にグループ・その他の権限があると起動できない。

```sh
server_seat="$HOME/.local/share/muse-server"
arch=$(uname -m)
if [ "$arch" = aarch64 ]; then arch=arm64; fi
install -Dm755 "dist/muse-bridge-server-linux-$arch" "$HOME/.local/bin/muse-bridge-server"
install -d -m 0700 "$server_seat" "$server_seat/data"
mkdir -p "$HOME/.config/systemd/user"
```

3. `$server_seat/config.toml` を作る。ID は席の値に、`192.0.2.1` は Server に割り当てられ、Client から到達できる閉域 IP に置き換える。`ss -ltn` で空きポートを選び、Client の `endpoint` にも反映する。**`[bridge]` より前にトップレベル項目を書く**。

```toml
guild_id = 100000000000000001
bot_user_id = 100000000000000002
channel_ids = [100000000000000003]
humans = [100000000000000004]
proxies = []
bot_loop_cap = 2147483647

[bridge]
listen = "192.0.2.1:8765"
lease_secs = 600
observe = false
ops_channel_id = 100000000000000005
```

| 項目 | 必須 | 意味・制約 |
|---|:---:|---|
| `guild_id` | 必須 | 対象サーバーの ID（0以外の数値）。DB と結びつき、後から変更できない |
| `bot_user_id` | 必須 | この席の Bot のユーザー ID（0以外の数値）。同上 |
| `channel_ids` | 必須 | 対象チャンネル（テキスト親・フォーラム親）の ID 列、1件以上。**スレッド ID は書かない**（起動拒否される） |
| `humans` | 必須 | Discord 上で Bot ではない人間のユーザー ID 列（空でも `[]` と書く）。登録された人間の通常投稿が応答対象になる。**Bot の ID を登録しても人間として扱われない** |
| `proxies` | 必須 | 代理 Muse として扱う Discord Bot のユーザー ID 列（空でも `[]` と書く）。自席へのメンション、または自席投稿への返信が応答対象になる。未購読スレッドの購読は開始できない |
| `bot_loop_cap` | 任意 | bot 同士の連続往復の上限。既定 `2147483647`（実質無制限） |
| `[bridge] listen` | 必須 | 待受（IP アドレスとポート。ホスト名は不可）。席の閉域インターフェースに限る |
| `[bridge] lease_secs` | 必須 | `read` の処理期限（0より大きい整数）。標準は 600 で、省略時の既定値はない |
| `[bridge] observe` | 任意 | 観測経路の有効化。既定 `false`。専用の観測先がある席だけ `true` |
| `[bridge] ops_channel_id` | 外部通知に必須 | 同一ギルドの専用テキストチャンネル。全席の `channel_ids` から外し、Bot に閲覧・送信を許可。省略時は構造化ログのみ |
| `[bridge.tls] cert` / `key` | 任意 | `wss://` 用（相対パスは config の場所から解決）。使う場合は両方必須。省略時は `ws://` で平文になるため、信頼できる閉域経路に限る |

4. 本人所有の通常ファイル `$server_seat/.env` を `0600` で作り、`DISCORD_TOKEN=値` と `BRIDGE_SECRET=値` を1行ずつ書く。サービスの環境に古い値を残さない。TLS を使う場合は `[bridge.tls]` に `cert = "chain.pem"` と `key = "key.pem"` を別行で追加し、証明書チェーンと本人だけが読める秘密鍵を配置する。
5. **起動前に** `touch "$server_seat/data/send_disabled"` を実行する。フラグ設置中の動作:

| 操作 | フラグ設置中 |
|---|---|
| Discord の受信・分類・記録、`wait`・`check`、`status`・`monitor` | 継続 |
| `read` | 可能（リースも発行される） |
| `observe` | 有効な席では継続 |
| `reply` / `silent` / `react` | `send_disabled` で拒否される。**停止中は `silent` でも item を閉じられない** |
| 既存の送信待ち | 送信処理がフラグを検出すると `blocked` で確定 |
| Server の運用通知 | 構造化ログだけを残し、Discord へ送らない |
| すでに送信中のリクエスト | 取り消せない。結果を照合する |
| 送信結果 `unknown` | 自動再送なし |

6. systemd のユーザーサービスで常駐化する。`~/.config/systemd/user/muse-bridge-server.service`:

```ini
[Unit]
Description=Muse Bridge Server

[Service]
ExecStart=%h/.local/bin/muse-bridge-server --config %h/.local/share/muse-server/config.toml
UMask=0077
Restart=on-failure
RestartSec=10s

[Install]
WantedBy=default.target
```

```sh
# 非対話 SSH で未設定の場合。対象ユーザーの manager と bus が必要
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
systemctl --user daemon-reload
systemctl --user enable --now muse-bridge-server.service
systemctl --user status muse-bridge-server.service
journalctl --user -u muse-bridge-server.service -n 30
```

今回の起動ログで `Gateway synchronized` を確認する。初回は通常チャンネルの最新投稿を開始位置とするので、試験投稿は同期後に行う。ログイン前から動かす席は linger の有効化を管理者に確認する。詳細は [daemon.md](daemon.md)。

### 2.2 Client

1. Muse の VM でバイナリを配置し、席ディレクトリを作る。

```sh
client_seat="$HOME/.local/share/muse-client"
arch=$(uname -m)
if [ "$arch" = aarch64 ]; then arch=arm64; fi
install -Dm755 "dist/muse-bridge-client-linux-$arch" "$HOME/.local/bin/muse-bridge-client"
install -d -m 0700 "$client_seat"
```

2. `$client_seat/config.toml` に次の1行を書く。接続先は Server の待受に合わせる。TLS を使う場合は証明書に合う `wss://bridge.example.org:8765` などに置き換える。URL に認証情報・クエリ・フラグメントを含めない。本人所有の通常ファイル `$client_seat/.env`（`0600`）には Server と同じ `BRIDGE_SECRET=値` だけを書く。

```toml
endpoint = "ws://192.0.2.1:8765"
```

3. 通信経路を用意する。直結できない席は CONNECT プロキシを使う: `run` の環境に `ws://` 用は `HTTP_PROXY`、`wss://` 用は `HTTPS_PROXY`（形式は `http://host:port`、認証情報付き URL は不可）、除外は `NO_PROXY`、独自 CA は `SSL_CERT_FILE`。小文字の環境変数が優先される。`wss://` は証明書とホスト名を検証し、失敗時も平文へ降格しない。認証付き中継が要る席は [daemon.md](daemon.md) の「席ごとの通信経路」に従い、中継の復旧手順まで用意する。**定期実行の環境にも同じプロキシ・CA 設定が要る**
Hatch の VM ではこの指定が必須になる。シェルにあらかじめ入っている `HTTP_PROXY`（一般出口プロキシ `hatch-egress-proxy:3128`）では tailnet 上の Server に届かず、`ensure` 後も `status` が `disconnected` のままになる。Client の実行環境と定期実行の環境の両方で、tailnet プロキシを指定すること。

```sh
HTTP_PROXY=http://hatch-egress-proxy:3130
http_proxy=http://hatch-egress-proxy:3130
```

`NO_PROXY` に Server の IP を足しても、VM から tailnet への直接経路がないため接続できない。
4. 初回確認（正常時の出力例つき）:

```sh
client="$HOME/.local/bin/muse-bridge-client"
config="$HOME/.local/share/muse-client/config.toml"
"$client" --config "$config" ensure   # => {"action":"started","pid":...}
"$client" --config "$config" ensure   # => {"action":"running","pid":...}（同じ PID）
"$client" --config "$config" status   # => {"head":"empty",...}（通信エラーが出ないこと）
```

`ensure` 直後は接続中の場合がある。`disconnected` や `gateway_unavailable` なら `status` を再確認し、続く場合は §6 へ進む。長い配置パスでは `/proc/self/fd` が必要。

以降の Client コマンドはすべて `"$client" --config "$config"` に続ける（例：`"$client" --config "$config" read`）。別のシェルやフックでは上記の変数を再設定するか、両方を絶対パスで指定する。

### 2.3 定期実行の登録（VM の外のランタイム）

| 経路 | 頻度 | 内容 |
|---|---|---|
| 回収フック | 60秒ごと | `check` を実行し、`wake:true` なら受け口を起こす |
| 復旧ジョブ | 標準120秒ごと | 必要な中継を確認・復旧 → `ensure` → `monitor` → `status`。`started` / `restarted` または `wake:true` なら同じ実行で受け口を1回起こす |
| 観測フック | 有効な席だけ | 信頼できる専用の実行元1つから `observe` を呼び、空でなければ `observations` だけを承認済みの観測先に渡す |

**登録は必須**。永続ホームの `~/.local/share/muse-client/` に `config.toml`、`.env`、下記の `check.sh` と `recover.sh`、必要な席では中継の復旧スクリプトと設定の正本を置く。スクリプトは本人所有 `0700`。バイナリは `~/.local/bin/`。VM 内だけの crontab や一時ディレクトリに依存しない。

**ランタイム管理の cron**：VM 外のタスク登録画面で次の2本を有効にする。実行先は現在の席の VM、ユーザーは席所有者、重複実行禁止、起床先は同じ受け口。スクリプトの結果を受け取る設定は下記。毎回ターンが始まる方式ならそのターンで処理する。

```cron
* * * * * /home/seat/.local/share/muse-client/check.sh
*/2 * * * * /home/seat/.local/share/muse-client/recover.sh
```

**Hatch の定期フック**：cron と二重登録しない。ランタイムのフック作成機能で次の2定義を登録する（`~/hooks/definitions/` の主要項目例。絶対パス・宛先は席に合わせ、時刻等の管理項目はランタイムに任せる）。

```json
[
  {"version":1,"id":"seat-check","enabled":true,"script_path":"/home/seat/.local/share/muse-client/check.sh","poll_interval_secs":60,"script_timeout_secs":50,"delivery":{"surface":"side_chat","to":"CHAT_ID"},"prompt":"未処理を確認し、ターン末尾に待機を1つ維持する"},
  {"version":1,"id":"seat-recover","enabled":true,"script_path":"/home/seat/.local/share/muse-client/recover.sh","poll_interval_secs":120,"script_timeout_secs":110,"delivery":{"surface":"side_chat","to":"CHAT_ID"},"prompt":"復旧結果と未処理を確認し、空でも待機を1つ維持する"}
]
```

**スクリプトの例**（Bash・jq、直結席）。次を両方の冒頭に置く。中継席では両方にプロキシ・CA の設定を加え、`recover.sh` の `ensure` 直前に席専用の `"$dir/ensure-relay.sh"` を実行する。中継の識別・起動・疎通確認まで成功時だけ続行する。

```bash
#!/bin/bash
set -euo pipefail
dir="$HOME/.local/share/muse-client"
cli() { "$HOME/.local/bin/muse-bridge-client" --config "$dir/config.toml" "$1" | tail -n 1 | jq -ce 'objects'; }
```

`check.sh` の続き：

```bash
result=$(cli check)
jq -ce 'select(.wake | type == "boolean") | {wake}' <<<"$result"
```

`recover.sh` の続き：

```bash
trap 'echo "{\"wake\":true,\"r3\":false,\"failure\":\"recovery\"}"; exit 0' ERR
ensured=$(cli ensure)
action=$(jq -er '.action | select(. == "started" or . == "restarted" or . == "running")' <<<"$ensured")
monitor=$(cli monitor)
status=$(cli status) || status='{}'
jq -ce --arg action "$action" --argjson status "$status" '
  select((.wake | type == "boolean") and (.waiting | type == "boolean")
         and (.processing | type == "boolean") and (.rearm_attempts | type == "number")) |
  {wake: ($action != "running" or .wake), action:$action, changes, waiting, processing,
   rearm_attempts, head:($status.head // "unavailable"),
   r3:(($status.head == "empty" and .waiting) or ($status.head == "leased" and .processing))}' <<<"$monitor"
```

実行元でこの最終行の `wake` を判定し、真なら受け口へ、偽なら無通知にする。Hatch ではこの JSON をフック用アダプターで `HATCH_HOOK_RESULT` の wake / silent 行に変換して終了 0 を返す。上の例は判定まで。ランタイム固有の配信処理と失敗通知を必ず接続する。`failure`、`head:unavailable`、起床引き渡し失敗、タイムアウト、異常終了は実行元から運用者へ知らせる。復旧スクリプトの途中終了時は受け口も起こす。`check` の失敗も実行元で記録・通知する。ID 固定の長時間抑制は使わない。

登録後に両方の実行履歴、実際の起床先、次周期の `waiting` を確認する。

- VM 交換後も登録が残り、後継 VM で席の所有者として実行できる。復旧ジョブは重複実行せず、終了後も中継と `run` が残る。中継は同じ接続先で停止時だけ起動し、利用可能になるまで確認する。失敗したら直結に切り替えない。
- `check` と `monitor` は単発。フックは終了 0 の JSON の `wake:true` / `false` をランタイムの `wake` / `silent` に変換する。ここでの `silent` はフックの判定で、CLI の `silent` は呼ばない。コマンド失敗・タイムアウト・JSON 不正・起床の引き渡し失敗は実行元から運用者へ知らせる。回収・復旧ジョブは `read` しない。
- `check` は `wait` と起床予約を共有する。`wake:true` を捨てない。`monitor` も席ごとに呼び出し元を1つに絞る。起床時に詳細を渡せない場合は受け口で `status` と待機の有無を確認する。通知を取り直すために `monitor` を再実行しない。
- `observe` は人間の投稿を最大16件返す。取得済みの観測は応答を失っても再取得できない。非公開スレッドを含む本文の共有範囲を確認し、出力をログに残さない。観測先にソケット・鍵・任意の CLI 実行権限を渡さない。

### 2.4 送信開始（ゴーライブ）

1. Server の Gateway 同期と Client の接続を `status` で確認する
2. `status` で `send_disabled:true`、`outbox_count` と `unknown_count` を確認する（新規席では両方 0）
3. **停止中の受信試験**：受け口に §3 の手順を設定し、`wait` を1つ張る。登録人間が対象の通常チャンネルに試験投稿を1件送る。フォーラムだけの席では、登録人間が新規投稿の先頭本文で自 Bot をメンションする。受け口が起床して `read` で取得したら、同じ受け口で試験 item の権限を保持し、解除までは投入を待つ。他の投稿を試験扱いで閉じない。
4. 送信開始の承認後、**Server ホストで今回設置したフラグだけ**を外す。標準配置なら `rm "$HOME/.local/share/muse-server/data/send_disabled"`。Client の `status` で `send_disabled:false` を確認する。
5. 受け口で試験 item を `silent` で閉じ、`ack:true` と `status:silent` を確認する。再取得があれば最新の権限を使う。ターン末尾に `wait` を1つ張り、§7 の送信開始後の往復を2回通す。

## 3. セッション運用（受け口チャットの作法）

- 1席につき受け口は1つ。同じ席を2つのチャットが消費しない
- `wait` は常に1つだけ張る。`already_waiting` が返ったら増設しない（既存の待機が生きている）
- `wait` の終了コードは 0 が起床、2 がタイムアウト（再武装する）、1 がエラー（原因と既存の待機を確認）。`monitor` 経由で起きたときも、未処理がなくても、ターン末尾に待機を確認する
- タイムアウトは既定3600秒。変更する場合は常駐 `run` と CLI をともに v1.0.1 以降に更新し、Client の `config.toml` に `wait_timeout_secs = 86400` のように秒数を整数で指定する（60〜86400）。次の `wait` から有効。ランタイム側のバックグラウンド実行にも時間制限がある場合は、設定した時間まで待機できることを確認する
- ターンの型: 起床 → `status` で概要確認 → `read` で item を取得（最大16件） → 必要なら `react` → `reply` か `silent` で**全 item を閉じる** → ターン末尾で `wait` を再武装する。再武装はランタイム管理のバックグラウンド実行で張り、終了が同じ受け口の次ターンに届く形にする（復旧ジョブの中で `wait &` しても起床にはつながらない）
- ID は64ビット整数として扱い、浮動小数点に変換しない
- `reply_nonce` は `read` で取得した値をそのまま使う。リース期限後の再取得で nonce は変わり、古い nonce の投入は拒否される。期限を過ぎても再取得される前なら以前の権限で処理できる
- `react` は item を閉じない。同じ nonce で続けて `reply` か `silent` を実行して閉じる。`react` はリース期限を延ばさない
- 結末の読み方: `replied` = 投稿成功、`silent` = 返信なしで閉じた、`failed`・`blocked`・`loop_capped` = 未送信、`unknown` = 送信結果不明
- `unknown` は自動再送しない。Discord 側の実在を照合し、人手で扱う
- `ack:false` や応答の喪失では未送信と断定できない。`status` で照合し、自動で再投入しない
- `{"error":"disconnected","submitted":false}`（終了コード1）は、その操作が Server へ送られていないことが確定している形。再接続後に `status` を確認し、未処理で他の投入や再取得がなければ元の nonce で操作できる。Server の再起動だけでは nonce は変わらない
- `read` の出力（本文と nonce）はログに残さない

### 返信・リアクションの入力例

`"$client" --config "$config" reply` などの**標準入力**に JSON を渡す。次の例の `item`・`channel_id`・`reply_nonce` は `read` の `items` 内の同じ1件から写す。スレッドでは `channel_id` はスレッド自身の ID。`read` の `message` は入力に含めない。

| コマンド | 1件分の入力例 |
|---|---|
| `react`（任意、Unicode 絵文字1つ） | `{"item":12,"channel_id":7,"reply_nonce":"取得した値","emoji":"👍"}` |
| `reply`（本文は空白だけにせず2000字以内） | `{"item":12,"channel_id":7,"reply_nonce":"取得した値","text":"確認しました"}` |
| `silent`（返信せず閉じる場合） | `{"item":12,"channel_id":7,"reply_nonce":"取得した値"}` |

`react` の成功は `status:reacted`。続けて `reply`・`silent` のどちらか一方を使う。この2コマンドは配列も受け付ける。`ack:true` は全件の結末を確認できたことを表す。Discord への返信成功は各 `results[].status` が `replied` かで判断する。応答を失ったら `status 12` のように元投稿 ID を指定し、返信は `status`、リアクションは `reactions` を照合する。

## 4. 常駐と自動復旧

- 復旧の起点は VM の外の定期実行（§2.3）。VM 内のプロセス同士で見張り合う形にしない
- 結果の読み方:

| コマンド・結果 | 意味 |
|---|---|
| `ensure` → `started` | 新規起動し、ローカル IPC が応答した |
| `ensure` → `running` | 既存 Client のローカル IPC が応答している。**Server への接続までは保証しない** |
| `ensure` → `restarted` | ハングを検知し、本人性を確認して再起動した。`status` で未処理と送信結果を確認する |
| `status` → `head:empty` | 同期済みで `open` なし。送信待ちや結果不明は別に確認する |
| `status` → `head:pending` | 処理可能な item あり |
| `status` → `head:leased` | 先頭 item が処理リース中（`remaining_ms` が残り期限） |
| `status` → `error:disconnected` | Client と Server の接続が未成立 |
| `status` → `error:gateway_unavailable` | Server が Discord 側の同期を確認できない。空キューと判断しない |
| `monitor` → `wake:false` | 新しく通知すべき変化なし。**既に通知済みの障害が継続している場合も `wake:false` になる** |
| `monitor` → `changes.unavailable` | 切断・照会エラー等。`gateway_unavailable` は初検出から120秒以上続いた時点の照会で通知する |
| `monitor` → `changes.unknown_count` / `changes.observe_missing` | 結果不明の件数、または観測予約の参照先が欠けた件数が変化した。`observe_pending` は未取得の観測件数 |
| `monitor` → `changes.recovered:true` | 通知済みの通信障害から復旧した |
| `monitor` → `changes.rearm_wait:true` | 受け口を起こして `wait` を再武装する必要がある |

- 正常確認は `ensure` の成功だけでも `monitor` の `wake:false` だけでも足りない。`status` で接続と同期を見る
- `rearm_wait` は要求。`waiting:true` が待機の確認。空席で不在を60秒以上空けて再確認すると要求し、未完了なら60秒以上空けて最大2回再試行する。その後も不在なら運用者に知らせる。再武装後の新しい不在は別に扱う
- VM の再起動・交換で Client と待機が消えても、定期実行が後継 VM で `ensure` → `monitor` を回し、受け口が起きて `wait` を張り直せば復旧する。復旧の確認は `status` と試験投稿で行う
- 固まった Client の終了は `ensure` が本人性検証つきで担う。手作業でプロセスを止める時は PID を特定し `/proc/<PID>/exe`・cmdline・fd を照合してから SIGTERM する。操作中のシェルを巻き込むおそれがあるため **`pkill` は使わない**。停止確認と起動は別の呼び出しに分ける。詳細は [停止と更新](daemon.md#停止と更新)

### 復旧の判定と外部通知

1. **R1** 必要な中継と Client が各1つで IPC が応答。**R2** `status` が正常で WS 接続・Gateway 同期済み。
2. **R3** R2 に加えて、空席なら `waiting:true`、処理再開なら `processing:true` と `head:leased`。§2.3 の例では `r3:true`。`processing` は今回の Client が空でない `read` を IPC に渡し、先頭がリース中という意味。以前の VM で取得したリースだけでは復旧扱いにしない。worker 停止時は期限後に `check` が再び起こせる。
3. 永続ホーム・ジョブ・経路・Server・Gateway が使え、リース待ちがない場合、VM 復帰後5分以内に R3 まで戻ることを目標にする。超過や `rearm_attempts:3` の次周期も未完了なら運用者へ通知。以降の再武装要求は30分ごと。**R4** 実機では実投稿による `wait` 起床と返信1件まで確認する。

Server は VM が停止したままでも、認証済み WS 不在180秒（`client_offline`）と同じ処理可能な先頭の停滞180秒（`processing_stalled`）を別々に検知する。復旧はそれぞれ `client_connected`、`processing_resumed`。`journalctl --user -u muse-bridge-server.service` の JSON、`delivery:sent` と運用先の実着信を確認する。`failed`・`rate_limited` は計3回まで、`unknown` は自動再送なし。`disabled`、`queue_unavailable`、通知失敗時は Server のログから運用者に知らせる。Server 再起動で監視状態は消える。通常の送信結果と混同しない。

## 5. 状態と保持

| 置き場 | 中身 |
|---|---|
| Server 席ディレクトリ | `config.toml`、`.env`、`data/queue.sqlite3`（投稿本文と返信権限を含む）、`data/send_disabled` |
| Client 席ディレクトリ | `config.toml`、`.env`、`run/`（自動生成されるソケット。稼働中に消さない） |
| VM の外のランタイム | 定期実行の登録、受け口チャット |

- 席ディレクトリは `0700`、`.env` は `0600`。DB は起動中 Server が排他利用する。ファイルをコピーしてバックアップする場合は復旧ジョブ・フック・再武装を休止し、[停止手順](daemon.md#停止と更新)で Client と Server を停止後、Server の席一式（config・.env・data）を権限ごと保護して退避する。再開後は定期実行と `wait` も戻す
- **投稿・送信結果は件数に応じて自動削除されない**ため、運用に伴い DB が増加する。空き容量と DB サイズを監視すること。運用者が独自に SQLite の行を削除しない
- Client の VM 交換でプロセスと待機は消える。永続ホームに古いソケットが残っても手で消さず `ensure` で復旧する。Client のバイナリ・設定・秘密と、VM 外の登録が後継 VM でも使えることを確認する。DB は Server ホストにある
- バイナリ更新と切り戻しは [release.md](release.md) と [daemon.md](daemon.md) の「停止と更新」に従う。更新と設定変更は分けて行い、古いバックアップで DB を上書きしない

### スレッドの購読と解除

許可親配下で `humans` の人間が自 Bot をメンションすると、その投稿から購読する。Bot の投稿では購読を開始しない。公開・Bot が読める非公開スレッド・フォーラムの先頭投稿も対象。Server 停止中の初回メンションも再起動時に探索する。初回導入・親再追加より前の未購読分は遡らない。アーカイブ中は再開を待つ。開始と解除には Server の時計を使うので時刻同期を確認する。

1. 解除先への投稿を一時止め、**解除前に**直近の投稿まで取り込まれたことを確認する。未処理・送信待ち・未観測を解消し、`unknown` は照合する。解除操作は DB に未取り込みの投稿を検査できず、解除時点までの履歴を以後の探索から除外する。
2. 保守中は復旧ジョブ・フック・再武装を休止し、対象席の Server を停止する。設定と `data/` を保護して退避する。標準配置では Server ホストで席の所有者が次を実行する。`THREAD_ID` に対象スレッド自身の ID を設定する。親 ID は使わない。

```sh
"$HOME/.local/bin/muse-bridge-server" \
  --config "$HOME/.local/share/muse-server/config.toml" unsubscribe "${THREAD_ID:?}"
```

3. 終了 0 と `{"unsubscribed":17}`（数値は指定 ID）を確認する。`thread has pending work` は解除拒否。Server を同じ設定で再開し、対象の未処理・返信やリアクションの送信待ち・未取得の観測を解消してからやり直す。DB を直接編集しない。
4. 通常の起動手順で Server を再開し、同期・Client の `status` を確認して定期実行と `wait` を戻す。過去の結果は残る。解除後は通常投稿だけでは再開せず、登録人間が新たに自 Bot をメンションすると再びその投稿から購読する。

## 6. 困った時の切り分け

まず Client の `status` を見る（`status` は起床予約もリースも変更しない）。

| 症状 | 見るところ |
|---|---|
| `error:disconnected` | Client は生きているが Server 未接続。中継・プロキシの生存と向き先、Server の生存、`BRIDGE_SECRET` の両側一致。Hatch の VM では §2.2 の tailnet プロキシ指定も確認する |
| `error:gateway_unavailable` | Server は生きているが Discord 同期ができていない。トークン、Message Content Intent、チャンネル権限、Discord 側の障害。**空キューと判断しない** |
| `head:leased` のまま進まない | 処理中の受け口が止まっている可能性。リース期限（標準600秒）後に再取得され nonce が変わる。再取得前に慌てて投入しない |
| `unknown_count` が 0 でない | `unknown_items` の元投稿 ID ごとに `status <ID>` と Discord 側を照合する。20件あれば `status --before <末尾のID>` で続きを取得する。件数は返信と各リアクションを別々に数える。確認後も記録は残る。再投入しない |
| 投稿しても起床しない | 分類対象か（`humans` / `proxies` / `channel_ids`、メンション条件、スレッドは購読済みか）。`wait` が張ってあるか。回収フックが動いているか。Server が Gateway 同期できているか |
| Server が起動を拒否する | DB は消さず、設定を直前の状態に戻す。`removed channel has pending work` は未処理の残っている対象を外そうとした拒否。席同一性の不一致は guild / bot の取り違え。[Server の引き継ぎ手順](../server/README.md)に従う |
| 送信だけ止めたい | Server 席の `data/send_disabled` を置く。受信・記録は続く。戻す前に `status` で送信待ちと `unknown` を照合する |
| Client が固まった | 手で殺さず `ensure` に任せる（本人性検証つきで再起動する）。識別できない対象は自動終了されないので、その場合は §4 の手動手順で照合してから止める |

## 7. 導入直後チェックリスト

### 導入完了

- [ ] Server と Client は同じ版で、それぞれの SHA-256 が `SHA256SUMS` の該当行と一致する。常駐 Client と CLI は同じバイナリを使う
- [ ] 席ディレクトリと秘密の所有者・権限が正しい（席 `0700`、`.env` `0600`）
- [ ] Server のログで Gateway 同期の完了を確認した
- [ ] `ensure` を2回実行し、2回目が同じ PID の `running`
- [ ] `status` に通信エラーがなく、`send_disabled:false`（送信開始後）、新規席で `outbox_count:0`・`unknown_count:0`

### 席が実際に生きていること

- [ ] §2.4 で停止中の試験投稿を `read` で取得し、解除後に `silent` で閉じた
- [ ] 登録人間の実投稿で、ランタイム管理下の `wait` が終了して受け口が起床する
- [ ] `read` で正しい投稿 ID・チャンネル ID が取れる
- [ ] `reply` が `ack:true` で、対象の `status` が `replied` になる
- [ ] Discord 側で、元投稿への返信が1件だけ届いている（二重がない）
- [ ] `react` → `reply` の併用と、`silent` で閉じる操作がそれぞれ1回通る
- [ ] 処理後に `head:empty` へ戻る
- [ ] **もう一度投稿し、人手による再武装なしで2回目も `wait` の終了から起床し、返信が1件だけ届く**。`check` による回収だけでは再武装を確認できない。2回目のターン末尾にも `wait` が1つある

### 自動復旧・継続運用

- [ ] VM 外の60秒周期の `check` が登録され、実行記録がある
- [ ] VM 外の120秒周期の復旧ジョブが登録され、実行記録がある（必要な席では中継の確認・復旧を含む）
- [ ] `rearm_wait` を検知して受け口の再武装まで到達できる
- [ ] 復旧失敗時の通知先を確認した
- [ ] 専用運用先と Server ログの監視を設定し、障害・復旧の両方が届くことを確認した
- [ ] DB の容量監視とバックアップ方法が決まっている
- [ ] 観測有効席では、観測先が返信権限を取得せず、観測を1回だけ受け取れる

VM 交換や障害注入の実地試験は、日常の導入確認とは分けて、検収済み・未検証を記録する。
