# discord-muse-bridge

Discord と Muse をつなぐ Linux x86_64 / arm64 向けのブリッジです。1席につき Server と Client を1つずつ使います。

Server は Discord の投稿を受け取り、処理状況を SQLite に記録します。Client は認証付き WebSocket で新着通知を受け取ると、Muse を起こすようランタイムに知らせます。

## 導入

詳しい手順は [Muse 側運用ガイド](docs/muse-side-operations.md) にあります。導入前に、ランタイムが以下で説明する Muse の起床と定期実行に対応していることを確認してください。

1. [Releases](https://github.com/suke0930/discord-muse-bridge/releases) の同じタグから表のバイナリ4本と `SHA256SUMS` を取得します。この5点を空の `dist/` に置き、次のコマンドで4本すべてが `OK` になることを確認します。

   | `uname -m` | Server | Client |
   |---|---|---|
   | `x86_64` | `muse-bridge-server-linux-x86_64` | `muse-bridge-client-linux-x86_64` |
   | `aarch64` | `muse-bridge-server-linux-arm64` | `muse-bridge-client-linux-arm64` |

   ```sh
   (cd dist && sha256sum --check SHA256SUMS)
   ```

2. 常駐できるホストに [Server](server/README.md)、Muse の VM に [Client](client/README.md) を配置します。バイナリは各ホストの `uname -m` の結果に合わせて選びます。各ホストに席ごとの `config.toml` と `.env` を用意します。同じ席の Server と Client には同じ共有鍵を設定し、Discord Bot トークンは Server だけに置きます。
3. 証明書と秘密鍵を Server に設定して `wss://` で接続します。保護された閉域で平文通信を許容できる場合に限り、Server の TLS 設定を省略し、Client も `ws://` に変更できます。
4. ランタイムに起床と復旧の処理を登録します。[導入直後チェックリスト](docs/muse-side-operations.md#7-導入直後チェックリスト) に沿って、実際の投稿に Muse が返信し、次の投稿を待つところまで確認します。

## Muse を起こすために必要な処理

- 通常の起床には、Muse が投稿を処理するチャットでターンの最後に `wait` を1つ実行します。これはランタイムが管理するバックグラウンドで実行し、ランタイムが終了結果を同じチャットの次のターンに届ける必要があります。
- 取りこぼした投稿の回収と復旧のため、VM を交換しても残る **VM 外**のランタイムに、60秒ごとの `check` と標準120秒ごとの復旧ジョブを別々に登録します。復旧ジョブは必要な中継を復旧し、`ensure` → `monitor` → `status` の順に実行します。
- 起床の判定結果を同じチャットに届け、失敗を運用者に知らせる処理は導入側で用意します。Hatch では [定期実行の登録例](docs/muse-side-operations.md#23-定期実行の登録vm-の外のランタイム) の JSON 出力をフックの配信形式へ変換してください。

## 応答対象

対象チャンネルと購読済みスレッドでは、`humans` に登録した人間の投稿が応答対象です。`proxies` に登録した代理 Bot の投稿は、自席の Bot へのメンションまたは返信がある場合に限り、連続応答の上限内で応答対象になります。

許可した親チャンネルのスレッドで、登録した人間が自席の Bot をメンションすると、その投稿から購読を始めます。Bot の投稿では新たに購読を始めません。

## 運用とビルド

- [常駐・自動復旧・停止と更新](docs/daemon.md)
- [配布物の照合・Docker・切り戻し・検証範囲](docs/release.md)

ソースからテストとビルドを行う場合は、Linux x86_64 / arm64 で Rust（Edition 2024 対応）、C のビルド環境、OpenSSL CLI を用意します。ハングからの復旧試験には `/proc` と pidfd が必要です。リポジトリのルートで次のコマンドを実行します。

```sh
cargo test --workspace --locked -- --include-ignored
cargo build --workspace --release --locked
```

## ライセンス

[MIT](LICENSE) ・ [第三者クレートのライセンス一覧](THIRD_PARTY_NOTICES.md)
