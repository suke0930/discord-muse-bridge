# discord-muse-bridge

Discord と Muse をつなぐ Linux x86_64 向けのブリッジです。**任意の1席につき Server 1つ・Client 1つ**を使います。Server が Discord の投稿を受け取り、SQLite に処理状況を記録します。Client は認証付き WebSocket で新着を受け、Muse のランタイムに起床を知らせます。

## 導入

詳しい手順は [Muse 側運用ガイド](docs/muse-side-operations.md) にあります。始める前に、ランタイムが下記の起床と定期実行に対応していることを確認してください。

1. [Releases](https://github.com/suke0930/discord-muse-bridge/releases) の**同一タグ**から `muse-bridge-server-linux-x86_64`、`muse-bridge-client-linux-x86_64`、`SHA256SUMS` を取得します。空の `dist/` にこの3点を置き、次のコマンドで両方が `OK` になることを確認します。

   ```sh
   (cd dist && sha256sum --check SHA256SUMS)
   ```

2. 常駐できるホストに [Server](server/README.md)、Muse の VM に [Client](client/README.md) を配置します。各ホストで席ごとに `config.toml` と `.env` を用意します。共有鍵は同じ席の両側でそろえ、Discord Bot トークンは Server だけに置きます。
3. 証明書と秘密鍵を Server に設定して `wss://` で接続します。保護された閉域で平文通信を許容できる場合に限り、Server の TLS 設定を省略し、Client も `ws://` に変更できます。
4. ランタイムに起床と復旧の処理を登録し、[導入直後チェックリスト](docs/muse-side-operations.md#7-導入直後チェックリスト) に沿って実際の投稿から返信、次の待機まで確認します。

## Muse を起こすために必要な処理

- **通常の起床：** 受け口のチャットでターンの最後に `wait` を1つ、ランタイム管理のバックグラウンドで実行します。ランタイムが終了結果を同じチャットの次のターンへ届ける必要があります。
- **取りこぼしの回収と復旧：** VM 交換後も残る **VM 外**のランタイムに、60秒ごとの `check` と、標準120秒ごとの復旧ジョブを別々に登録します。復旧ジョブは必要な中継を復旧し、`ensure` → `monitor` → `status` を実行します。
- **配信の接続：** 起床判定を受け口へ届け、失敗を運用者へ知らせる処理は導入側で用意します。Hatch では [定期実行の登録例](docs/muse-side-operations.md#23-定期実行の登録vm-の外のランタイム) の JSON 出力をフックの配信形式へ変換してください。

## 応答対象

対象チャンネルと購読済みスレッドでは、`humans` に登録した人間の投稿が応答対象です。`proxies` に登録した代理 Bot は、自席の Bot へのメンションまたは返信がある場合に限り、連続応答の上限内で対象になります。

許可した親チャンネル配下のスレッドは、登録した人間が自席の Bot をメンションした投稿から購読します。Bot の投稿では新規購読を開始しません。

## 運用とビルド

- [常駐・自動復旧・停止と更新](docs/daemon.md)
- [配布物の照合・Docker・切り戻し・検証範囲](docs/release.md)

ソースから確認する場合は、Linux x86_64 で Rust（Edition 2024 対応）、C ビルド環境、OpenSSL CLI を用意し、リポジトリのルートで実行します。ハングからの復旧試験には `/proc` と pidfd が必要です。

```sh
cargo test --workspace --locked -- --include-ignored
cargo build --workspace --release --locked
```

## ライセンス

[MIT](LICENSE) ・ [第三者クレートのライセンス一覧](THIRD_PARTY_NOTICES.md)
