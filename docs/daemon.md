# Server と Client の常駐・復旧

1席につき Server と Client の `run` を各1プロセス動かす。以下は新規導入用の例。既存の Bot や同じ席のプロセスがある場合は、先に引き継ぎと停止の時刻を決める。秘密、投稿本文、返信権限はログに残さない。

## Server：systemd のユーザーサービス

[Server の設定](../server/README.md)に従い、バイナリを `~/.local/bin/muse-bridge-server`、席の `config.toml` と `.env` を `~/.local/share/muse-server/` に置く。席は `0700`、`.env` は本人所有の `0600`。同じ場所の `data/` を永続化し、DB と付随ファイルをまとめて保持する。サービスの環境に古い `BRIDGE_SECRET` や `DISCORD_TOKEN` を残さない。

`~/.config/systemd/user/muse-bridge-server.service` の例：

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
# 非対話 SSH で未設定の場合。対象ユーザーの manager と bus を確認する
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
systemctl --user daemon-reload
systemctl --user enable --now muse-bridge-server.service
systemctl --user status muse-bridge-server.service
```

ログイン前から動かす場合は管理者と user manager の自動起動（linger）を確認する。再起動を繰り返す場合は `journalctl --user -u muse-bridge-server.service -n 30` で設定・権限・接続先を確認し、原因解消後に `systemctl --user restart muse-bridge-server.service`。DB の不一致では元の席設定に戻し、DB は消さない。

## Client：ホームから `ensure` を定期実行する

**標準の復旧起点は VM の外にあるエージェントランタイムの cron またはフック。** 席ごとに登録し、VM 交換後も登録が残って後継 VM でコマンドを実行できることを確認する。VM 内の cron、常駐プロセス同士の監視、手動ログインだけに依存すると、VM と一緒に復旧手段も失う。

| 経路 | 実行元・頻度 | 役割 |
|---|---|---|
| 通常の起床 | 受け口チャットの各ターン末尾 | ランタイムのバックグラウンド実行で `wait` を1つ張り、終了を同じ受け口に届ける。 |
| 未処理の回収 | ランタイムの独立したフック、60秒ごと | `check` が `wake:true` なら受け口を起こす。復旧ジョブが遅れてもこの登録は残す。 |
| 自動復旧・監視 | ランタイムの定期実行、標準120秒 | 必要な中継を復旧し、`ensure` → `monitor` → `status`。起動・再起動時は同じ実行で受け口を起こす。 |

### 配置と初回確認

Linux の永続ホームに次を置く。`/etc` や user systemd の永続性には依存しない。

- `~/.local/bin/muse-bridge-client`（実行可能）
- `~/.local/share/muse-client/{check,recover}.sh` と必要な中継の復旧資材（本人専用）。[cron と定期フックの登録例](muse-side-operations.md#23-定期実行の登録vm-の外のランタイム)の一方を必ず登録する。
- `~/.local/share/muse-client/`（本人専用、`0700`）。[Client の設定](../client/README.md)に従って `config.toml` と本人所有の `.env`（`0600`、`BRIDGE_SECRET` のみ）を置く。席ごとに別ディレクトリを使う。`run/` は自動生成される。

席の所有者として、下記の通信経路を用意してから初回の動作を確認する。`status` は接続完了後に確認する。

```sh
client="$HOME/.local/bin/muse-bridge-client"
config="$HOME/.local/share/muse-client/config.toml"
"$client" --config "$config" ensure
"$client" --config "$config" status
```

`ensure` は起動した `run` に環境の `BRIDGE_SECRET` を渡さず、席の `.env` を読ませる。プロキシや独自 CA が必要なら、定期実行時も `HTTPS_PROXY`、`NO_PROXY`、`SSL_CERT_FILE` などを設定する。子は別プロセスグループで起動し、標準入出力と標準エラーを閉じて `/dev/null` に向ける。

**長い配置パス**：Linux のソケット名の上限を超える場合、Client は検査済みの `run/` を開き、`/proc/self/fd/<番号>/muse.sock` 経由で待ち受け・接続する。実体は席の `run/muse.sock` のまま。設定変更は不要で、短いパスには従来の名前を使う。長いパスでは各呼び出し元で `/proc/self/fd` が利用できることを確認する。

長いパスでの動作を確認するには、専用のテスト環境で `run/muse.sock` までの絶対パスが108バイト以上になるように配置し、上記の `ensure` を2回実行する。初回 `started`、2回目 `running` で同じ PID、接続後の `status` が正常なら合格。既存席から移す場合は先に[停止と更新](#停止と更新)に従い、同じ席の `run` を並行起動しない。

### 席ごとの通信経路

席の定期実行設定に、実行ユーザー、永続ホーム、Client と設定の絶対パス、プロキシ・CA の環境変数、中継の要否と復旧方法、起床先の受け口を登録する。対話シェルの初期化に依存しない。Client の `config.toml` では `endpoint` が必須。任意の `wait_timeout_secs`（既定3600秒）は `wait` の待機時間だけを変える。

- **直結・認証不要の CONNECT**：中継の起動手順は省略する。プロキシを使う場合は [Client の環境変数](../client/README.md) を設定する。
- **上流の CONNECT に認証が必要な席**：席で承認した中継の実行ファイル、設定、認証情報の取得手段も VM 交換後に復元できるようにする。毎回、Client より先に中継の稼働を確認し、停止時だけ起動する。正常時に重複起動せず、対象の識別・起動・利用可能になるまでの確認を時間内に完了できる環境固有のコマンドを用意する。識別不能なプロセスを停止しない。中継の待受は席の利用範囲に限定する。
- Client が接続するのは認証情報を含まない中継の `http://host:port`。`ws://` は `HTTP_PROXY`、`wss://` は `HTTPS_PROXY` に設定し、優先される小文字の変数や `NO_PROXY` で意図せず経路が変わらないことを確認する。上流認証は中継側で行う。Client は認証情報付き URL を拒否する。秘密はフック定義・起動引数・ログに書かない。

`ensure` は中継を管理せず、稼働中の `run` の環境変数も更新しない。中継だけが消えた場合は同じ接続先で中継を復元し、既存 Client の再接続に任せる。設定や中継のアドレスを変更した場合は[停止と更新](#停止と更新)に従う。

### 外部ランタイムに登録する復旧ジョブ

死活監視には WS の Ping/Pong・再接続と `ensure`・`monitor` を使う。`monitor` は照会時の接続断を通知し、未処理の取りこぼしは60秒ごとの `check` で回収する。

同じ席の復旧ジョブが重ならず、ジョブ終了後も中継と `run` が残る実行方式を選ぶ。フックの制限で起動できない場合は、ランタイム管理の cron で実行する。cron が毎回エージェントを起動する環境では推論コストも確認する。各操作にタイムアウトを設け、ジョブが失敗しても次の周期は実行する。`ensure` と `monitor` はどちらも単発のコマンドで、定期実行を登録する機能はない。

1. 中継が必要な席では毎回、中継を確認・復旧する。失敗したら直結へ切り替えず、失敗を通知して次周期に再試行する。
2. `"$client" --config "$config" ensure` を実行し、終了 0 と最終行 JSON の `action` を確認する。`started`・`restarted` なら今回の起床を確定する。`running` はローカル応答を示す。どの結果でも次へ進む。
3. `"$client" --config "$config" monitor` を1回実行し、終了コードと標準出力の JSON を読む。`wake:true` なら起床を追加し、`changes` 内の変化をすべて扱う。cron で受け口のターンがすでに始まっていれば、そのターンで扱う。
4. `status` で同期を確認。手順2で起床が確定した場合は `monitor` が `wake:false` でも起こす。複数の理由は1回の起床にまとめる。後段の失敗でも起床を捨てない。中継・CLI の失敗、タイムアウト、JSON 不正、起床の引き渡し失敗は実行元から運用者に知らせる。失敗箇所、席、時刻、終了コードだけを記録する。

`monitor` の出力例：

```json
{"wake":true,"changes":{"recovered":true,"rearm_wait":true},"waiting":false,"processing":false,"rearm_attempts":1}
```

`monitor` は変化を通知する。`wake:false` でも切断が続いている場合がある。起動・復旧後は `status` で接続と同期を確認する。`unknown` は再送しない。`monitor` の呼び出し元は席ごとに1つに絞る。出力を捨てたり別の監視が先に取得したりすると、通知の抑制中に受け口へ届かなくなる。

### `rearm_wait` から次の起床まで

1. `changes.rearm_wait:true` を検知したら、未処理がなくても受け口を起こす。フックが結果の詳細を渡せない環境では、受け口の起床時手順に「ターン末尾で必ず待機を確認」を含める。判定を取り直すために `monitor` を再実行しない。
2. 受け口が未処理を通常どおり処理し、ターン末尾に `"$client" --config "$config" wait` を **ランタイム管理のバックグラウンド実行** で1つ張る。終了を同じ受け口の次ターンに結び付ける。既存の待機があれば維持する。`already_waiting` で増設を繰り返さない。復旧ジョブ内で単に `wait &` としても受け口に終了結果は届かない。
3. `wait` の終了 0 は通常処理、2 はタイムアウトなので再武装、1 はエラー内容と既存待機を確認する。張り直しや起床の引き渡しに失敗したら運用者に知らせ、30分後の再通知だけに頼らない。回収フックや復旧ジョブは `read`・`reply`・`silent`・`observe` を実行しない。

`waiting:true` は IPC で生きた待機を確認したことを示す。不在を60秒以上隔てて再確認した時に `rearm_wait` を要求し、未完了なら60秒以上隔てて最大2回再試行する。`rearm_attempts` は3で止まり、以後は30分間隔。3回目の後も未完了なら運用者に知らせる。待機登録・リース中の観測・`run` 再起動で計測をリセットする。起動時の外部ジョブによる即時起床はこの計数に含めない。

外部ジョブは [復旧の判定と外部通知](muse-side-operations.md#復旧の判定と外部通知) の R1〜R3 を毎回確認する。必要な経路とサービスが使え、リース待ちがない場合は VM 復帰後5分以内が目標。`processing:true` は今回の `run` で空でない `read` を IPC に渡し、先頭がリース中であることを示す。worker の生存や送信完了までは保証しない。古いリースは期限を待ち、`check` で再取得を促す。空席は `waiting:true` を確認する。実機では次の実投稿で R4 まで確認する。

### `ensure` の結果と復旧時の確認

| 結果 | 確認すること |
|---|---|
| 終了 0、`{"action":"started","pid":123}` | 新しく起動しローカル IPC が応答した。もう一度呼ぶと同じ PID で `running` になる。 |
| 終了 0、`running` | ローカル IPC は生きている。Server 切断中は `run` に再接続を任せる。`status` が `disconnected` なら経路・認証・Server、`gateway_unavailable` なら Discord 側の同期を確認する。 |
| 終了 0、`restarted` | ローカル応答が2回連続で各3秒途絶え、対象を検証して再起動した。`status` で未処理と送信結果を確認し、結果不明の投稿を再投入しない。 |
| 終了 1 | 復旧未確認。権限、設定、残存プロセスを確認する。起動直後の異常終了は手動で同じ設定の `run` を前景実行して診断し、終了させてから `ensure` を再試行する。 |

ハング時は同一 UID のソケット相手を再確認し、Linux の pidfd で対象を固定する。`/proc` で実行ファイルのデバイス番号・inode、`--config` の絶対パスと `run` 引数、開いている席の `run/` を照合できた場合だけ SIGKILL を送り、ロック解放を待つ。旧版・別コピー・相対パス起動、pidfd 非対応、`/proc` の制限、ソケット欠落などで識別できなければ自動終了しない。IPC だけ応答する内部障害は検出できない。稼働中に `run/` やソケットを削除しない。

### 自動復旧の検収

承認済みの専用環境で行う。試験中は手動で中継・`ensure`・`monitor`・`wait` を起動せず、外部の実行記録と `status` で確認する。

- **VM 交換**：中継（必要な席）・Client・待機が同時に失われても、外部の登録が後継 VM で動く。永続ホーム、実行 CPU、権限、CA、経路を確認する。必要な中継と `run` が各1つ、次周期も同じ PID、`status` が正常、受け口の待機が1つに戻り、次の試験投稿で起床できれば合格。単独プロセスの停止試験とは結果を分ける。
- **待機消失**：空の席で `wait` だけが消えた状態から、`rearm_wait` → 受け口の起床 → 待機1つの復元を確認する。次の試験投稿で `wait` 終了からターンが始まり、返信が1件だけ届くことを確認する。`check` 経由の回収だけで再武装を合格にしない。
- **中継だけの停止**：対象席で中継が復旧し、Client の PID を維持して再接続できることを確認する。各試験で停止時刻、外部ジョブ実行、再接続、再武装までの時間と重複の有無を記録する。専用環境がないケースは未検証とする。

## 停止と更新

1. 更新前に処理中の返信を終え、`status` で送信待ち・結果不明を確認する。緊急時は [Server の送信停止手順](../server/README.md)を使う。
2. VM 外の復旧ジョブを休止し、中継の復旧処理・`ensure`・`monitor` の終了を待つ。起床フックと `wait` の再設定も保守中は休止する。`ensure` は停止中の Client を起動するため、停止確認には使わない。
3. Client の起動元で当該 `run` を停止する。手動の場合は直近の PID を手掛かりに、所有者、`/proc/<PID>/exe`、`/proc/<PID>/cmdline` の席パスと `run`、`/proc/<PID>/fd/` の席の `run/` を照合し、確認した対象だけに SIGTERM を送る。識別できない場合は中断する。操作中のシェルや他の席を巻き込まないよう `pkill` は使わず、SSH での停止確認と起動は別の呼び出しにする。
4. Server は `systemctl --user stop muse-bridge-server.service` で停止する。次回ログイン時も停止を保つなら `systemctl --user disable --now muse-bridge-server.service` を使う。
5. 更新時は停止後に DB と設定を安全な場所に退避し、旧バイナリを残して検証済みの同じ版に両側を交換する。Server を `systemctl --user start muse-bridge-server.service` で起動し、必要な中継を復旧する。Client で `ensure` と `status` を確認して外部の復旧ジョブ・回収フック・`wait` を再開する。切り戻す場合も両側を停止し、旧版の DB 互換性を確認する。更新後の投稿記録を古いバックアップで上書きしない。
