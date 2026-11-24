# 0031. ストアリンク機能の配信中判定は、起動時の Get Streams と stream.online / stream.offline の通知で持つ

- Status: Accepted
- 効力: 既定
- Date: 2026-11-24
- Related: [ストアリンクのピン留め spec](../superpowers/specs/2026-11-24-tcyb-pin-game-store-link-design.md), [ADR-0029](0029-post-store-link-via-helix-send-then-pin-separately.md)

## Context

ストアリンク機能は、オフライン中のカテゴリ変更（`channel.update`）には反応しない。そのため、`channel.update` を受けたときに配信中かどうかを知る必要がある。`channel.update` のイベント自体は配信状態を持たない。Helix の Get Streams は、配信開始の直後しばらくは配信を返さないことがある。

## Decision

- `[store_link].enabled = true` のときは、`stream.online` と `channel.update` に加えて `stream.offline`（version `1`、condition `broadcaster_user_id`）も購読する。
- 起動時に一度だけ Get Streams で配信中かどうかを取る。その後は `stream.online` で配信中、`stream.offline` でオフラインに切り替える。
- `enabled = false` のときは、購読一覧を従来と同じに保つ。

## Alternatives rejected

- **`channel.update` を受けるたびに Get Streams を呼ぶ** — 配信開始の直後は Get Streams が配信を返さないことがある。そのため、開始直後のカテゴリ変更を取りこぼす。呼び出しの回数も増える。
- **`stream.online` を受けたら以後ずっと配信中とみなす** — 配信が終わったことを知る手段がない。終了後のカテゴリ変更にも反応してしまう。

## Consequences

- 購読が 1 つ増える。追加の権限は要らない。
- EventSub の再接続中に届いた `stream.online` / `stream.offline` は失われる。その間に配信状態が変わると、次に届く通知まで判定がずれる。再接続のときに状態を取り直すかどうかは、今回は決めていない。
