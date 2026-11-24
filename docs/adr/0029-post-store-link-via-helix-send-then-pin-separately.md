# 0029. ストアリンクは Helix の Send Chat Message で投稿し、Pin Chat Message で期間なしにピン留めする

- Status: Proposed
- 効力: 制約
- Date: 2026-11-24
- Related: [ストアリンクのピン留め spec](../superpowers/specs/2026-11-24-tcyb-pin-game-store-link-design.md), [ADR-0026](0026-receive-sub-events-via-chat-notification.md)

## Context

配信開始時とカテゴリ変更時に、プレイ中ゲームのストアリンクを bot アカウントから投稿し、配信終了までピン留めしたい。tcyb が持つトークンは bot アカウント（チャンネルのモデレーター）のユーザーアクセストークンだけである（ADR-0026）。

Twitch API の仕様（2026-11 時点）は次のとおり。

- ピン留め（`PUT /helix/chat/pins`）は対象メッセージの `message_id` を要する。`duration_seconds` を省くと配信終了までピン留めされる。ピン留めできるメッセージはチャンネルに 1 つだけで、新しくピン留めすると前のものは自動で置き換わる。スコープは `moderator:manage:chat_messages`。
- Send Chat Message（`POST /helix/chat/messages`）は投稿したメッセージの `message_id` を返す。スコープは `user:write:chat`。`pin: true` を付けると投稿と同時にピン留めできるが、その場合のピン留めは常に 20 分で、期間を変えられない。
- 既存の IRC 送信（`PRIVMSG`）は、送ったメッセージの ID を送り手に返さない。
- `stream.online` と `channel.update`（v2）の購読には認可が要らない。条件は `broadcaster_user_id` だけで、`channel.update` のイベントは `category_id` を持つ。

## Decision

- EventSub で `stream.online` と `channel.update`（v2）を購読する。
- リンクは Helix の Send Chat Message で bot アカウントから投稿する。`pin` フラグは使わない。
- 返ってきた `message_id` を、`duration_seconds` を付けずに Pin Chat Message でピン留めする。
- リンクの無いカテゴリに変わったときは、この機能が最後にピン留めした `message_id` を Unpin Chat Message で外す。新しいリンクに替えるときは、ピン留めの自動置き換えに任せる。
- `auth-code` が要求するスコープに `user:write:chat` と `moderator:manage:chat_messages` を追加する。既存の利用者は再認可が必要になる。

## Alternatives rejected

- **既存の IRC `PRIVMSG` で投稿する** — 送ったメッセージの ID が返らないため、ピン留め API に渡せない。
- **Send Chat Message の `pin: true` で投稿と同時にピン留めする** — ピン留めが 20 分に固定され、「配信終了まで固定」というゴールを満たさない。
- **20 分ごとに投稿し直す、または Update Pinned Chat Message で延長し続ける** — 定期処理が増えるうえ、`duration_seconds` の上限は 1800 秒で、延長を止めると外れてしまう。期間なしのピン留めなら 1 回の呼び出しで済む。
- **配信者本人のトークンで投稿・ピン留めする** — ADR-0026 と同じ理由で、2 つ目のアカウントのトークン保管が要る。bot はモデレーターなのでピン留めできる。

## Consequences

- チャットへの送信経路が 2 つになる。翻訳の返信は IRC、ストアリンクは Helix から送る。
- スコープを追加するので、移行時に `auth-code` を 1 回実行し直す必要がある。bot アカウントがモデレーターでなければ、ピン留めは 403 で失敗する。
- ピン留めは 1 チャンネルに 1 つだけなので、配信者が手でピン留めしていたメッセージは、この機能のピン留めで置き換わる。外すときは、この機能が最後にピン留めしたメッセージだけを外す。
- 将来 Twitch がピン留めの仕様（1 つだけ・期間なし）を変えたら、この決定の前提が崩れる。
