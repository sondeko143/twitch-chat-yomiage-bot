# 0030. ストア URL は Twitch のゲームの IGDB ID から IGDB websites を引いて決め、その問い合わせは tcyb 内に持つ

- Status: Accepted
- 効力: 既定
- Date: 2026-11-24
- Related: [ストアリンクのピン留め spec](../superpowers/specs/2026-11-24-tcyb-pin-game-store-link-design.md), [ADR-0002](0002-extract-igdb-as-separate-crate.md), [ADR-0003](0003-duplicate-auth-headers.md)

## Context

カテゴリ（Twitch のゲーム）からストアページの URL（Steam を優先し、無ければ itch.io）を決める必要がある。間違ったゲームのリンクをピン留めするのが、この機能で一番まずい失敗である。

Twitch の Get Games（`GET /helix/games`）は、ゲームごとに IGDB の ID（`igdb_id`、無ければ空文字列）を返す。IGDB の `websites` には、ゲームごとにストアページの URL が種別付きで登録されている。IGDB の認証は、同じ Twitch アプリの `client_id` / `client_secret` で取る client_credentials トークンで行う。

IGDB を扱うコードは、すでにワークスペースメンバ `igdb`（単一バイナリクレート）にある。ただし `igdb` は `image` に依存しており、ADR-0002 はその依存を本体 `tcyb` から外すために切り出したものである。

## Decision

- ストア URL は「Twitch のゲーム ID → Get Games の `igdb_id` → IGDB `websites` の Steam / itch.io の URL」の順にたどって決める。Steam があればそれを使い、無ければ itch.io を使う。
- 設定にゲームと URL の対応表があれば、IGDB より優先する。
- IGDB への問い合わせ（client_credentials トークンの取得と `websites` のクエリ）は `tcyb` の中に書く。`igdb` クレートとは共有しない。

## Alternatives rejected

- **`igdb` クレートをライブラリ化して `tcyb` から呼ぶ** — `igdb` は `image` に依存しているので、画像処理部分を feature に切り分けない限り、ADR-0002 で外した依存が `tcyb` に戻る。共有したいのはトークン取得と 1 クエリだけなので、構成を変えるほどの量ではない。ADR-0003 と同じく、凝集と単純さを DRY より優先する。
- **共有用の新しいクレートを作る** — ADR-0003 と同じ理由で過剰。
- **ゲーム名で Steam / itch.io を直接検索する** — 名前の部分一致で別のゲームを拾う危険がある。itch.io には公式の検索 API も無い。誤ったリンクのピン留めを避けることを優先する。
- **Twitch のゲーム名で IGDB を検索する** — Get Games が `igdb_id` を直接返すので、名前検索の曖昧さを持ち込む理由が無い。

## Consequences

- client_credentials トークンの取得処理が `tcyb/src` と `igdb/src` の 2 か所に並ぶ。Twitch の OAuth の仕様が変わったら両方を直す。
- `igdb_id` が空のゲーム、または IGDB に Steam / itch.io の URL が登録されていないゲームには、対応表を書かない限りリンクが出ない。とくにインディーゲームの itch.io は登録漏れが多いと見込んでいる。
- IGDB のレート制限は、`igdb` クレートと同じ Twitch アプリで共有する（ADR-0002）。呼び出しはカテゴリ変更のたびに 1 回程度なので、問題にならないと見込んでいる。
