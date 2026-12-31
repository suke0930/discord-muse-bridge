# Linux x86_64 / arm64 向けリリース

## 取得と照合

[Releases](https://github.com/suke0930/discord-muse-bridge/releases) の同じタグから、次の4本と共通の `SHA256SUMS` の計5点を取得し、空の `dist/` に置く。

| Linux の `uname -m` | Server | Client |
|---|---|---|
| `x86_64` | `muse-bridge-server-linux-x86_64` | `muse-bridge-client-linux-x86_64` |
| `aarch64` | `muse-bridge-server-linux-arm64` | `muse-bridge-client-linux-arm64` |

チェックサムは取り違えや破損を検出する。配布元の認証には使えない。

```sh
(cd dist && sha256sum --check SHA256SUMS)
```

4本すべてが `OK` になったら、Server ホストと Muse の VM でそれぞれ `uname -m` を確認し、表から対応するバイナリを選ぶ。[Muse 側運用ガイド](muse-side-operations.md) に従って `install -m755` で配置する。動的リンクのため、対象環境で起動、CA、プロキシ、再接続を確認する。同じタグの[第三者クレートのライセンス一覧](../THIRD_PARTY_NOTICES.md)も参照する。リンク状況の確認対象は x86_64 版。

## v1.0.1 への更新

Client の `wait_timeout_secs` は省略できる。既存の設定では従来どおり3600秒でタイムアウトする。変更する場合は[更新手順](#更新と切り戻し)に従い、常駐 `run` と CLI を両方更新してから [Client の設定](../client/README.md#wait-のタイムアウト)に追加する。v1.0.0 に戻す場合は、旧 Client が未知のキーを拒否するため、起動前に `wait_timeout_secs` を削除する。

## v1.0.0 の検証範囲

以下は自動復旧・通知機能（7c）の実機試験結果。arm64 での実機試験は含まない。ここでの番号は試験ケースを示す。運用ガイドの復旧段階とは区別する。

| ケース | 結果 | 確認範囲 |
|---|---|---|
| R7：Client 停止中の投稿 | 合格 | 接続不在と処理停滞を別々に検知し、それぞれの障害・復旧通知と、復帰後の返信1件を確認 |
| R3：処理リース中の中断 | 注記付き合格 | リース中に VM ランタイムの再起動と自動復旧が発生。期限後に同じ投稿を再取得し、返信が1件だけ届いた。処理担当だけを停止する条件とは異なる |
| R8：消失・再発・起床の引き渡し失敗 | 一部実施 | 初回の Client 停止から自動起動・待機復元まで。再停止や引き渡し失敗などの追加試験は未実施 |
| R6：空席での VM 交換 | 未実施 | 後継 VM での自動復旧と次の投稿による起床は未確認 |

R7 と R3 の投稿には登録した代理 Bot のメンションを使用した。登録した人間からの投稿による両ケースの確認は行っていない。

## GitHub Actions

[release.yml](../.github/workflows/release.yml) は、新規タグの push のうち `v` と数字3組（例 `v1.2.3`）だけをビルドする。リポジトリ側でタグを保護し、レビュー済みのコミットにだけ付ける。`Cargo.lock` も追跡対象にする。

1. x86_64 は `ubuntu-24.04`、arm64 は `ubuntu-24.04-arm` を使う。各ランナーで CPU と Rust のホストを確認し、`cargo test --workspace --locked -- --include-ignored` と `cargo build --workspace --release --locked` をネイティブで実行する。
2. 各ランナーで Server と Client のチェックサムを記録する。同じ CPU 用の Docker イメージを作り、イメージの CPU と実行ユーザーを確認する。コンテナから取り出した Server と配布用 Server をバイト単位で照合し、非 root・ネットワークなし・読み取り専用の環境で秘密なしの起動が拒否されることを確かめる。
3. 両方の成功後、別ジョブで4本のチェックサムを1つの `SHA256SUMS` にまとめ、ビルド時の値と照合する。タグの参照先を確認し、4本と `SHA256SUMS` の計5点を GitHub Release の下書きに添付する。既存の下書きやリリースがあれば停止する。添付途中で失敗した場合も、残った下書きを確認してから再実行を判断する。自動公開もコンテナレジストリへの push も行わない。

ジョブ間の Actions artifact は保存期間1日で、閲覧範囲は Actions の権限に従う。公開リポジトリでは下書きの公開前にも取得され得る。配布前にリポジトリの可視性を確認する。

### 下書きの確認と公開

タグのコミット、レビュー済みの SHA、Actions の実行対象が一致することを確認する。下書きの添付5点を取得して[照合](#取得と照合)し、不一致なら公開を中止する。対象 CPU、導入ガイド、第三者表示、既知の制約、切り戻し条件を本文に記載する。承認後に GitHub Releases で公開し、再取得した5点を再確認する。

## Docker で Server を動かす場合

タグと同じ [Dockerfile](../server/Dockerfile) を使う。ビルド対象は配布物だけの `dist/` とし、席のディレクトリ、`.env`、証明書、秘密鍵、DB を入れない。Server の再ビルドは不要。ホストの CPU に合うコマンドを片方だけ実行する。`BINARY_ARCH` は配布名の末尾を指定する（既定は `x86_64`）。

```sh
# x86_64
docker build --platform linux/amd64 --build-arg BINARY_ARCH=x86_64 -f server/Dockerfile -t muse-bridge-server:v1.0.1 dist
```

```sh
# arm64（aarch64）
docker build --platform linux/arm64 --build-arg BINARY_ARCH=arm64 -f server/Dockerfile -t muse-bridge-server:v1.0.1 dist
```

以下は UID を変換しない Linux Docker の例。席専用の非 root ユーザーで、`SEAT` に席ディレクトリの絶対パス、`TAILNET_IP` にホストの Tailscale IPv4 アドレスを設定する。`config.toml` と `.env` は [Server の手順](../server/README.md) に従い、コンテナ内の `listen` は `0.0.0.0:8765` にする。ホストの公開先は指定 IP に限定し、同一 Docker ネットワークからの接続も制限する。信頼できる閉域以外では TLS を有効にする。

```sh
set -eu
: "${SEAT:?}" "${TAILNET_IP:?}"
test "$(id -u)" -ne 0
test -f "$SEAT/config.toml"
test -f "$SEAT/.env"
mkdir -p "$SEAT/data"
chmod 700 "$SEAT" "$SEAT/data"
chmod 600 "$SEAT/.env"
docker run --rm --read-only --user "$(id -u):$(id -g)" \
  --mount "type=bind,src=$SEAT,dst=/seat,readonly" \
  --mount "type=bind,src=$SEAT/data,dst=/seat/data" \
  -p "$TAILNET_IP:8765:8765" muse-bridge-server:v1.0.1
```

イメージの既定 UID/GID は `65532:65532`。上の例では `.env` と `data/` の所有者に合わせる。外部の `data/` に SQLite と `send_disabled` が残る。席ごとにディレクトリを分け、同じ席で旧版と新版を同時に起動しない。

## 更新と切り戻し

1. 更新と[席設定の変更](../server/README.md#席設定と-db-の引き継ぎ)を分ける。処理中の返信を終え、送信待ちを解消してから[送信を停止](../server/README.md#障害時の動作)し、`status` で `send_disabled:true`、`outbox_count:0` を確認する。
2. [停止と更新](daemon.md#停止と更新)に従い、外部ジョブを休止し両側を停止する。設定・秘密・`data/` 一式を権限ごと保護して退避し、使用中のバイナリまたはイメージも残す。同じ席設定と `data/` で両側を同じリリースに更新する。
3. 起動拒否時は DB を作り直さず、設定とログを確認する。切り戻す場合は両側を停止し、現在の DB・設定との互換性を確認できた公開版に限り、Server と Client を一緒に戻す。対応する版がなければ送信停止を維持し、原因を調べる。古いバックアップで更新後の受付・送信記録を上書きしない。
4. Gateway 同期、Client の接続、`unknown`・`blocked` の照合が済んでから、今回設置した停止フラグだけを外す。外部ジョブと `wait` の再開を確認する。結果不明の送信は再投入しない。
