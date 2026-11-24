# tcyb read-chat のストアリンク自動ピン留め Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development（推奨）
> または superpowers:executing-plans。実行の規律は implementer-led-execution に従う。

ADR:
- [0029](../../adr/0029-post-store-link-via-helix-send-then-pin-separately.md)（Proposed / 制約）— Helix の Send Chat Message で投稿し、Pin Chat Message で期間なしにピン留めする。
- [0030](../../adr/0030-resolve-store-url-via-igdb-websites-inside-tcyb.md)（Proposed / 既定）— Twitch の `igdb_id` から IGDB `websites` を引いて URL を決め、IGDB の問い合わせは `tcyb` 内に持つ。

Task 5 で両 ADR を実装と突き合わせ、裏づけが取れたら `Accepted` に昇格させる。

Spec: [2026-11-24-tcyb-pin-game-store-link-design.md](../specs/2026-11-24-tcyb-pin-game-store-link-design.md)

**Goal:** 機能を有効にした `read-chat` が、配信開始時とカテゴリ変更時にプレイ中ゲームのストア URL（Steam 優先、無ければ itch.io）を bot アカウントから投稿し、配信終了までピン留めする。

**Architecture:** EventSub に `stream.online` と `channel.update` の購読を足し、受けた通知を新しいストアリンク処理へ渡す。この処理は URL を決め（設定の対応表 → Twitch Get Games の `igdb_id` → IGDB `websites`）、Helix で投稿してピン留めする。失敗しても警告ログを出すだけで、`read-chat` の他の処理は止めない。

**Tech Stack:** Rust 2021 / tokio / reqwest 0.13 / serde_json / config 0.13（既存のまま。新規依存なし）。

## Global Constraints

- 対象クレートは `tcyb` のみ。`igdb` クレートは変更せず、依存もしない（ADR-0030）。新規依存は追加しない。
- 設定キー（逐語）: 新テーブル `[store_link]`。
  - `enabled`（bool、省略時 `false`）。`false` のときは購読の追加も投稿もせず、`read-chat` は従来と同じに動く。
  - `[[store_link.overrides]]`（配列、省略時は空）。各要素は `game`（文字列）と `url`（文字列）。`game` は Twitch のカテゴリ名（`category_name`）またはカテゴリ ID（`category_id`）と完全一致したら当たりとする。
- `auth-code` のスコープに `user:write:chat` と `moderator:manage:chat_messages` を追加する。既存のスコープは 1 つも落とさない。
- 追加する EventSub 購読（逐語）: `stream.online`（version `1`、condition `broadcaster_user_id`）、`channel.update`（version `2`、condition `broadcaster_user_id`）。`[store_link].enabled = false` のときは購読しない。
- 投稿の経路（逐語）: `POST https://api.twitch.tv/helix/chat/messages`（`broadcaster_id`、`sender_id` = bot の ID、`message`）。`pin` フラグは使わない。
- ピン留めの経路（逐語）: `PUT https://api.twitch.tv/helix/chat/pins`（クエリ `broadcaster_id` / `moderator_id` = bot の ID / `message_id`）。`duration_seconds` は付けない。外すときは `DELETE https://api.twitch.tv/helix/chat/pins`（同じクエリ）。
- 投稿の本文はストア URL 1 つだけ。前後に文字を付けない。
- URL の選び方（逐語）: 対応表 → IGDB の Steam → IGDB の itch.io → 該当なし。IGDB へは `GET https://api.twitch.tv/helix/games?id=<category_id>` の `igdb_id` を使ってたどる。`igdb_id` が空文字列なら IGDB は引かない。
- IGDB `websites` の Steam / itch.io を表す種別値は、実装時に IGDB 公式ドキュメントで確認してテストに逐語で固定する（plan 時点では未確認）。
- IGDB の認証は、設定の `client_id` / `client_secret` で取る client_credentials トークンで行う。トークン取得のコードは `igdb/src` から写してよい（ADR-0003 と同じ扱い）。
- `stream.online` は `type` が `live` のときだけ反応する（`rerun` などの配信種別では投稿しない）。
- ピン留めの失敗・投稿の失敗・URL 解決の失敗では `read-chat` を終了させない。失敗は理由とともに `warn` ログに出す。HTTP 401 / 403 は「スコープ不足、または bot がモデレーターでない」と分かる文言にする。
- clippy の閾値（`clippy.toml`）は緩めない。
- 各 task の終わりは `just check` が緑の状態でコミットする。PR 前に `just ci` を全緑にする。
- コミットメッセージは既存履歴に合わせ、`feat(tcyb): ...` / `docs(...): ...` の形で本文は日本語にする。

## Implementer Authority

この plan が拘束するのは 3 つだけ: **公開契約**（各 task の「契約」欄の名前・型・方向）、
**Global Constraints の逐語値**、**各 task の受入基準**。

それ以外 — 内部設計、関数・ファイルの分割、命名、アルゴリズム、テストの設計と粒度、
エラー処理の形、依存の使い方 — はすべて実装者が決める。plan に書かれていない実装を
選んだことは逸脱ではない。

この plan が参照する ADR のうち、実装者を拘束するのは **効力: 制約** のものだけ。**既定** と
**便宜** は「なぜ今こうなっているか」の記録であって、守る義務はない。より良い方法があれば
変えてよい。変えたら report の逸脱1行に書く。

plan の記述より良い方法を見つけたら、良い方を採る。plan は使い捨てなので書き換えない。
その選択が adr-writing の基準に当たるならトリガ2 で ADR を起票する。

停止して人間に確認するのは、上の 3 つのいずれかを**変える必要がある**と判断したときだけ。

### Task 1: 設定とスコープ

**目的:** `[store_link]` 設定を読めるようにし、`auth-code` のスコープを増やす。

**範囲:** `tcyb/src`（設定・認可）、`tcyb/config.toml.example`、初回起動時に生成される設定雛形。

**契約**
- Produces: `Settings` から `[store_link]` の `enabled` と、`overrides`（`game` / `url` の組の並び）を取り出せる。後続 task はこれを使う。

**受入基準**
- [ ] `[store_link]` を書かない設定ファイルが従来どおり読め、機能は無効になる。
- [ ] `enabled = true` と `[[store_link.overrides]]` を複数書いた設定が読め、書いた順に取り出せる。
- [ ] `auth-code` が要求するスコープに `user:write:chat` と `moderator:manage:chat_messages` が含まれ、既存のスコープも全部残っている（テストで検証）。
- [ ] 設定雛形と `tcyb/config.toml.example` に、`[store_link]` の 2 つのキーがコメント付きで載っている。

**検証**
`just check` が緑。上の読み込み・スコープの検証がテストとして含まれている。

**コミット単位:** 設定・スコープ・雛形を 1 コミット。

### Task 2: ストア URL の解決

**目的:** カテゴリ（ID と名前）からストア URL を 1 つ決める。

**範囲:** `tcyb/src`（Helix の Get Games 呼び出し、IGDB の問い合わせ、選択ロジック）。

**契約**
- Consumes: Task 1 の `overrides`。
- Produces: カテゴリ ID とカテゴリ名を受け取り、URL があれば 1 つ、無ければ「無し」を返す非同期の解決処理。失敗（HTTP エラー等）は「無し」と区別して呼び出し側へ返す。Task 4 が使う。

**受入基準**
- [ ] 対応表にカテゴリ名かカテゴリ ID が一致する要素があれば、IGDB を引かずにその URL を返す。
- [ ] 対応表に無く、IGDB に Steam と itch.io の両方があれば Steam を返す。
- [ ] 対応表に無く、IGDB に itch.io だけがあれば itch.io を返す。
- [ ] どれも無い、または `igdb_id` が空なら「無し」を返す。
- [ ] 上の 4 つが、ネットワークに依存しないテストで検証されている（ローカルの偽サーバや、応答 JSON から選ぶ純粋な関数など、方法は実装者が決める）。
- [ ] IGDB のトークンは呼び出しのたびに取り直さない。期限切れか 401 のときに 1 回だけ取り直す。

**検証**
`just check` が緑。

**コミット単位:** URL 解決を 1 コミット。

### Task 3: Helix の投稿・ピン留め・ピン外し

**目的:** bot アカウントでメッセージを投稿し、その ID でピン留め・ピン外しを行う API 呼び出しを用意する。

**範囲:** `tcyb/src` の Helix API 呼び出し（既存の共有 HTTP クライアントと認証ヘッダを使う）。

**契約**
- Produces:
  - 投稿: broadcaster ID・sender ID・本文を受け取り、送られたメッセージの `message_id` を返す。`is_sent` が false なら、`drop_reason` を含むエラーを返す。
  - ピン留め: broadcaster ID・moderator ID・message ID を受け取り、成功なら値なしで返す。
  - ピン外し: 同じ引数で、成功なら値なしで返す。
  - Task 4 がこの 3 つを使う。

**受入基準**
- [ ] 投稿・ピン留め・ピン外しが、Global Constraints の逐語のメソッド・パス・パラメータで送られることが、ローカルの偽サーバに対するテストで検証されている。ピン留めに `duration_seconds` が付いていないことも検証されている。
- [ ] 投稿の応答が `is_sent: false` のとき、エラーになることがテストで検証されている。
- [ ] 401 / 403 の応答は、呼び出し側でスコープ不足やモデレーター権限の不足と分かる形のエラーになる。

**検証**
`just check` が緑。

**コミット単位:** API 呼び出しを 1 コミット。

### Task 4: きっかけの判定と read-chat への配線

**目的:** `stream.online` / `channel.update` を購読し、条件を満たしたら Task 2 → Task 3 の順に呼ぶ。

**範囲:** `tcyb/src`（EventSub の購読一覧と通知の受け口、`read-chat` の起動処理）。

**契約**
- Consumes: Task 1 の設定、Task 2 の解決処理、Task 3 の 3 つの API 呼び出し。
- Produces: なし（`read-chat` の内部の振る舞い）。

**受入基準**
- [ ] `enabled = true` のとき、購読一覧に `stream.online` と `channel.update` が Global Constraints どおりに入る。`enabled = false` のときは入らず、購読一覧は従来と同一である（テストで検証）。
- [ ] `stream.online`（`type` が `live`）を受けると、そのときのカテゴリについて 1 回だけ投稿・ピン留めする。カテゴリは通知に含まれないので、Helix から取る（取り方は実装者が決める）。
- [ ] 配信中の `channel.update` で、カテゴリ ID が直前と違えば投稿・ピン留めする。同じなら何もしない。
- [ ] `read-chat` を配信の途中で起動した場合も、起動後の最初の `channel.update` が、タイトルなどカテゴリ以外の変更だけなら投稿しない。カテゴリが変わったなら投稿する。
- [ ] オフライン中の `channel.update` では何もしない。
- [ ] 新しいカテゴリの URL が「無し」で、この機能が前にピン留めしたメッセージがあれば、そのメッセージのピンを外す。前のピン留めが無ければ何もしない。
- [ ] URL の解決・投稿・ピン留め・ピン外しのどれかが失敗しても、EventSub の受信・読み上げ・次の通知への反応が続く。失敗は `warn` ログに出る。
- [ ] 上のきっかけの判定（開始時・カテゴリ変更・タイトルだけの変更・オフライン中・途中起動・ピン外し）と失敗後の継続が、ネットワークに依存しないテストで検証されている。
- [ ] ストアリンクの処理は、EventSub の受信ループを待たせない（遅い IGDB 応答で他の通知の読み上げが遅れない）。

**検証**
`just check` が緑。

**コミット単位:** 購読の追加と配線を 1 コミット（大きければ 2 つに分けてよい）。

### Task 5: ドキュメント、ADR の突き合わせ、フルゲート

**目的:** 利用者向けの説明を書き、ADR の Status を片付け、`just ci` を通す。

**範囲:** `tcyb/README.md`、`docs/adr/0029-*.md`、`docs/adr/0030-*.md`、`docs/adr/README.md`。

**契約**
- Consumes: Task 1〜4 の実装。

**受入基準**
- [ ] `tcyb/README.md` に、`[store_link]` の有効化手順と設定例、対応表の書き方（`game` はカテゴリ名かカテゴリ ID と完全一致）が書かれている。
- [ ] 必要な権限（追加の 2 スコープ、bot アカウントがモデレーターであること）と、既存の利用者は `auth-code` で再認可を 1 回行う必要があること（`refresh-token` ではスコープが増えないこと）が書かれている。
- [ ] 配信の途中で起動したときは次のカテゴリ変更まで投稿しないこと、配信者が手でピン留めしたメッセージはこの機能のピン留めで置き換わることが書かれている。
- [ ] ADR-0029 / 0030 を実装と突き合わせ、裏づけが取れたものは Status を `Accepted` にし、索引の Status 列も合わせる。覆ったものは adr-writing の手順で扱う。
- [ ] `just ci` が exit code 0。

**検証**
`just ci` が exit code 0。

**コミット単位:** ドキュメントと ADR の Status 更新を 1 コミット。
