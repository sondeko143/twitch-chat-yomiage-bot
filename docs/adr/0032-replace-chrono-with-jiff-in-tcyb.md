# 0032. tcyb の時刻処理を chrono から jiff へ置き換える

- Status: Accepted
- 効力: 既定
- Date: 2026-11-25
- Related: RUSTSEC-2026-0543

## Context

RustSec に chrono の保守停止の通知（RUSTSEC-2026-0543）が出た。脆弱性ではないが、安全な更新版は無い。保守されない依存には、将来脆弱性が見つかっても修正版が出ない。いったんは `deny.toml` と `.cargo/audit.toml` の両方で ignore して品質ゲートを通した。

tcyb が時刻を使うのは次の 3 つ。

- 受信時刻・取得時刻を UTC の時点として持つ。
- monitor の配信口では、その時点を JSON の文字列として流す。
- 視聴者ログ・`show-chatters` の行と、monitor の画面表示では、時刻をローカル時刻に直して書式化する。

配信口の JSON では、時刻が RFC 3339（UTC、`Z` 付き）の文字列で流れている。送信側と受信側は別プロセスで、版が混ざりうる。

## Decision

- tcyb の chrono 依存を外し、jiff（`serde` feature）に置き換える。UTC の時点は `jiff::Timestamp`、ローカルの日時は `jiff::civil::DateTime` で表す。ローカル時刻への変換は OS のタイムゾーン（`TimeZone::system()`）で行う。
- 配信口の時刻の表現は RFC 3339 の文字列のまま変えず、プロトコル版も上げない。
- RUSTSEC-2026-0543 の ignore を `deny.toml` と `.cargo/audit.toml` から外す。

## Alternatives rejected

- **chrono のまま ignore を続ける** — 保守されない依存を抱え続けることになる。後で脆弱性が出たときに、置き換えを急ぐことになる。
- **time へ置き換える** — `OffsetDateTime` の serde は、既定では RFC 3339 の文字列にならない。配信口の書式を保つには、時刻のフィールドごとに `time::serde::rfc3339` の指定が要る。ローカル時刻を取る `now_local` は、Unix ではマルチスレッドのプロセスでエラーを返すことがある。jiff は `Timestamp` の serde がそのまま RFC 3339 で、OS のタイムゾーンもそのまま引ける。

## Consequences

- RustSec の advisory を ignore しない状態に戻る。
- 配信口の時刻の書式は、小数秒の桁の出し方だけが変わる。chrono は 3 桁単位で出していた（例 `.500`）。jiff は末尾の 0 を詰めて出す（例 `.5`）。どちらの書き方も RFC 3339 で、新旧どちらの受信側も読める。
- jiff を使う範囲は tcyb の中に限る。tcyb の外へ jiff の型を出す口は無い。
