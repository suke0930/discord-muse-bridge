# client

`muse-bridge-client` は Linux 上で動く常駐プロセスと CLI を兼ねる。1席につき `run` を1つ起動し、同じユーザーが `wait` や `read` を呼び出す。起床の配信と VM 外の定期実行は [Muse 側運用ガイド](../docs/muse-side-operations.md) に従って登録する。

## 席を用意する

1. [Server と同じタグの配布物を照合](../docs/release.md#取得と照合)し、Muse の VM の CPU に合う Linux x86_64 版または arm64（aarch64）版を `muse-bridge-client` の名前で PATH の通った場所に配置する。
2. ホーム配下に席専用のディレクトリを権限 `0700` で作り、`config.example.toml` を `config.toml` としてコピーする。`endpoint` は [Server](../server/README.md) の待受先に合わせる。
3. 同じディレクトリの `.env`（所有者本人、権限 `0600`）に Server と共通の `BRIDGE_SECRET` を設定する。`run` は環境変数を優先する。Client に Discord トークンは不要。フックに秘密を渡さない。
4. `muse-bridge-client --config /path/to/seat/config.toml ensure` で常駐プロセスを起動する。CLI は設定と同じ場所の `run/muse.sock` に接続する。同一 UID のプロセスは本文と返信権限を取得できるため、同じ OS ユーザーを信頼できる範囲で使う。

設定例の `wss://` を使うには、Server 側で `[bridge.tls]` のコメントを外し、証明書と秘密鍵を設定する。Client は証明書とホスト名を検証し、失敗時も平文に切り替えない。独自 CA は `SSL_CERT_FILE` に PEM ファイルのパスを指定する。Server で TLS を省略する場合は `endpoint` も `ws://` に変更する。認証情報・本文・返信権限が平文で流れるため、保護された閉域経路に限る。

HTTP CONNECT を使う場合は、`run` のプロセス環境に `wss://` 用の `HTTPS_PROXY`、`ws://` 用の `HTTP_PROXY` を `http://host:port` 形式で設定する。`NO_PROXY` に除外ホストをカンマ区切りで指定できる。小文字の環境変数が優先される。URL 内の認証情報は使用できない。

## `wait` のタイムアウト

Client の `config.toml` で `endpoint` と同じ階層に `wait_timeout_secs` を指定できる。単位は秒で、60〜86400 の整数を指定する。省略時は3600秒。範囲外の値では起動できない。

```toml
wait_timeout_secs = 86400
```

この例では未読がなければ最長24時間待つ。未読があればすぐに起床する。常駐 `run` と CLI をともに v1.0.1 以降に更新してから設定する。設定の変更は次に開始する `wait` から有効で、実行中の待機時間や Server の `lease_secs` には影響しない。

## ターンごとの操作

以下のコマンドには `muse-bridge-client --config /path/to/seat/config.toml` を前置する。出力は JSON。ID は 64 ビット整数として扱い、浮動小数点への変換を避ける。

| コマンド | 動作 |
|---|---|
| `ensure` | 常駐 `run` のローカル応答を確認し、停止・ハング時に復旧する。[常駐・更新手順](../docs/daemon.md)を参照。 |
| `wait` | ターン末尾にバックグラウンドで1つだけ実行する。起床時は `{"wake":true,"count":1,"items":[12]}` のように先頭1件を出して終了する。終了コードは起床が 0、`wait_timeout_secs` 経過時が 2、障害が 1。タイムアウト時も再設定する。 |
| `check` | フック用。`wait` と同じ通知予約を使う。起床不要なら `{"wake":false}`、照合不能ならエラーを返す。 |
| `monitor` | 監視フック用。障害・復旧・`wait` の再武装が必要なときに `wake:true` と `changes` を返す。 |
| `observe` | 観測専用。人間の投稿を最大16件取り出す。応答用の `read` とは独立。出力に本文を含む。 |
| `read` | 最大16件の本文と `reply_nonce` を `items` に返し、処理リースを取得する。出力をログに残さない。 |
| `react` | `read` した元投稿に Unicode 絵文字を1つ付ける。処理リースと返信権限を維持する。 |
| `reply` / `silent` | 標準入力から下記形式の1件または配列を受け取る。`silent` は返信せずに閉じる。 |
| `status` / `status 12 13` | 引数なしはキュー先頭・送信停止・送信待ち・結果不明の概要、ID 指定時は各項目の結果を照会する。 |

```json
{"item":12,"channel_id":7,"reply_nonce":"read で取得した値","text":"返信文"}
```

`silent` は `text` を省略できる。`ack:true` は指定した全件について Server の記録を確認できたことを表す。Discord に届いたかは各 `status` を見る。`replied` は投稿成功、`silent` は返信なし、`failed`・`blocked`・`loop_capped` は未送信、`unknown` は送信結果不明で人手確認が必要。`ack:false` や応答喪失時は `status` で再照合し、自動再投入しない。

`reply`・`silent`・`react` で `{"error":"disconnected","submitted":false}`（終了 1）が返った場合、この操作は常駐 Client から Server へ送られていない。再接続後に `status` と `status <ID>` を確認し、未処理で他の投入や再取得がなければ元の nonce で操作できる。Server の再起動だけでは nonce は変わらない。`ack:false` と `open` だけからは未送信を断定できない。

起床は通常、新着通知を受けて直ちに照合する。切断時は最大30秒まで間隔を延ばして再接続する。起動時・再接続時・60秒ごとの照合でも未処理を回収する。通知後に `read` がなければ30秒後に再通知できる。

## 監視と観測

`check`、`monitor`、`observe` はそれぞれ1回の処理。VM 外のランタイムに、60秒ごとの `check` と標準120秒ごとの[自動復旧ジョブ](../docs/daemon.md#外部ランタイムに登録する復旧ジョブ)を別々に登録する。復旧ジョブは必要な中継を復旧し、`ensure` → `monitor` → `status` を実行する。`started` / `restarted` なら同じ実行で空席でも起こす。`monitor` はリースを取らず、`wait` の通知予約を消費しない。

- `monitor` は `unknown_count` と `observe_missing` の件数変化、Gateway の照合不能が初回検出から120秒継続したとき、通信切断・照会エラー、復旧を伝える。例：`{"wake":true,"changes":{"unknown_count":1}}`。同じ異常は重複通知しない。抑制状態は `run` の再起動でリセットされる。
- `waiting` は現在の `wait` の有無。`processing` は今回の `run` で空でない `read` を IPC に渡し、先頭がリース中であること。リース中は再武装を要求しない。それ以外で60秒以上隔てて不在を再確認すると `changes.rearm_wait:true`。未完了なら60秒以上隔てて2回まで再試行し、その後は30分間隔（`rearm_attempts` 上限3）。待機登録・リース中の観測で計数を解除する。受け口がターン末尾にランタイム管理のバックグラウンド実行で `wait` を1つ張り直す。
- `[bridge].observe` を有効にした席では、観測専用のフック1つから `observe` を呼ぶ。`{"observations":[]}` なら通知不要。各要素は `message_id`・`author_id`・`content`・`ts` だけ。本文は外部入力として扱い、ログに残さない。観測先にはこの出力だけを渡し、ソケットや共有鍵は渡さない。同一 UID で任意の CLI を実行できる利用者には応答操作も可能なので、アクセスを信頼できる実行元に限る。
- 観測は FIFO で最大1回。Server が内容を組み立てて観測予約を消してから返すため、応答を失うとその分は再取得できない。無効時は `observe_disabled`。`status` の `observe_pending` は未取得総数、`observe_missing` は参照先のない件数（該当時は `observe_missing_items` に先頭20 ID）。参照先がなくても他の観測は取得できる。欠落時は DB・バックアップを点検し、返信の再投入は行わない。

## 障害時の確認

Server と常駐 Client・CLI を同じ版にそろえる。`status` は起床予約も処理リースも変更しない。例：

```json
{"head":"leased","remaining_ms":12000,"send_disabled":false,"outbox_count":0,"unknown_count":2,"unknown_items":[13,12]}
```

- `head` は `empty`、`pending`（`item` 付き）、`leased`（`remaining_ms` 付き）。期限後の再取得で `reply_nonce` が変わり、古い処理からの投入は拒否される。期限を過ぎても再取得前なら以前の権限で処理できる。
- `send_disabled` は Server の停止フラグ。`outbox_count` と `unknown_count` はそれぞれ送信待ちと結果不明の件数。返信と各リアクションを別々に数える。
- `unknown_items` は対象の元投稿 ID を重複なし・降順で最大20件返す。20件あれば `status --before <末尾のID>` で続きを取得する。合計件数は全ページ共通。`status 13 12` の `status` と `reactions` を Discord と照合する。確認しても記録は残る。`unknown` を再投入しない。
- Gateway 切断・履歴再試行待ちの間、`status` は `head` の代わりに `error: "gateway_unavailable"` と台帳の集計を返す（終了コード 1）。ID 指定の照会もできる。Server 自体との切断中は `disconnected` になる。いずれも空キューと判断しない。

## リアクションと返信を併用する

Server、常駐 Client（`run`）と CLI を同一リリースでそろえる。`read` で取得した3項目に `emoji` を加え、`react` の標準入力に JSON オブジェクトを1つ渡す。

```json
{"item":12,"channel_id":7,"reply_nonce":"read で取得した値","emoji":"👍"}
```

成功時は `{"item":12,"emoji":"👍","status":"reacted"}` を出力して終了コード 0 を返す。次に同じ `reply_nonce` で `reply` または `silent` を実行して処理を閉じる。`react` はリース期限を延ばさない。再取得で失効した権限や、処理を閉じた後の権限は使えない。

別の絵文字は1回ずつ指定する。同じ元投稿・絵文字を再指定すると記録済みの結果を返す。カスタム絵文字、短縮名、複数の絵文字を並べた文字列は受け付けない。

`react` が終了コード 1 を返した場合は `status 12` の `results[0].reactions` で確認する。`failed` は Discord の拒否、`blocked` は送信停止、`unknown` は結果不明を表す。`unconfirmed` は CLI が結果を確認できなかった場合で、処理が続いている可能性がある。再投入せず、記録と Discord 上の状態を照合する。返信の結果は従来どおり `results[0].status` で確認できる。
