//! ストアリンクを投稿・ピン留めするきっかけの判定（`[store_link]`）。
//!
//! 配信開始（`stream.online` の `type` が `live`）と、配信中のカテゴリ変更
//! （`channel.update` のカテゴリ ID が直前と違う）で、そのカテゴリのストア URL を
//! 投稿してピン留めする。URL が無いカテゴリへ移ったとき、および新しいカテゴリの
//! 解決・投稿・ピン留めに失敗したときは、この機能が前にピン留めしたメッセージの
//! ピンを外す（前のゲームのリンクを残さない）。
//!
//! 処理は EventSub の受信ループとは別タスクで、通知を 1 件ずつ順に処理する
//! （遅い IGDB 応答で読み上げを待たせない）。失敗は `warn` に出して次の通知へ進む。

use crate::api;
use crate::chat::with_shared_token_refresh;
use crate::eventsub::NotificationEvent;
use crate::store::SharedStore;
use crate::store_link::StoreLinkResolver;
use log::{info, warn};
use std::future::Future;
use tokio::sync::mpsc::UnboundedReceiver;

/// Twitch のカテゴリ。カテゴリ未設定のチャンネルでは `id` が空文字列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Category {
    pub id: String,
    pub name: String,
}

/// 判定が使う外向きの処理。本番は Helix / IGDB（[`HelixActions`]）、テストは偽物。
pub(crate) trait StoreLinkActions {
    /// 配信者が今配信中か。
    fn is_live(&self) -> impl Future<Output = anyhow::Result<bool>> + Send;
    /// 配信者の今のカテゴリ。
    fn current_category(&self) -> impl Future<Output = anyhow::Result<Category>> + Send;
    /// カテゴリのストア URL（`None` = 該当なし）。
    fn resolve(
        &self,
        category: &Category,
    ) -> impl Future<Output = anyhow::Result<Option<String>>> + Send;
    /// bot として本文を投稿し、メッセージ ID を返す。
    fn post(&self, message: &str) -> impl Future<Output = anyhow::Result<String>> + Send;
    fn pin(&self, message_id: &str) -> impl Future<Output = anyhow::Result<()>> + Send;
    fn unpin(&self, message_id: &str) -> impl Future<Output = anyhow::Result<()>> + Send;
}

/// 通知を受けるたびに更新する判定の状態。
#[derive(Debug, Default)]
pub(crate) struct Trigger {
    /// 配信中か（起動時の Get Streams と stream.online / stream.offline で追う）。
    live: bool,
    /// 直前に見たカテゴリ ID。起動時に引けなかったら `None`（不明）。
    category: Option<String>,
    /// この機能が最後にピン留めしたメッセージの ID。
    pinned: Option<String>,
}

impl Trigger {
    /// 起動時の状態を作る。配信の途中で起動しても、最初の `channel.update` を
    /// カテゴリの変更と取り違えないよう、今のカテゴリを基準として覚える。
    /// 引けなかったものはオフライン・カテゴリ不明として始める。
    pub(crate) async fn start<A: StoreLinkActions>(actions: &A) -> Self {
        let live = actions.is_live().await.unwrap_or_else(|e| {
            warn!("ストアリンク: 配信中かを調べられなかった（オフラインとして始める）: {e:#}");
            false
        });
        let category = match actions.current_category().await {
            Ok(c) => Some(c.id),
            Err(e) => {
                warn!(
                    "ストアリンク: 今のカテゴリを引けなかった（次の変更通知を基準にする）: {e:#}"
                );
                None
            }
        };
        Self {
            live,
            category,
            pinned: None,
        }
    }

    /// 通知 1 件に反応する。失敗しても状態は次の通知に使える形のまま残る。
    pub(crate) async fn handle<A: StoreLinkActions>(
        &mut self,
        actions: &A,
        notification: &NotificationEvent,
    ) {
        let event = &notification.event;
        match notification.subscription_type.as_str() {
            "stream.online" => {
                if event["type"].as_str() != Some("live") {
                    info!(
                        "ストアリンク: 配信種別が live でないので投稿しない: {}",
                        event["type"]
                    );
                    return;
                }
                self.live = true;
                match actions.current_category().await {
                    Ok(c) => {
                        self.category = Some(c.id.clone());
                        self.publish(actions, &c).await;
                    }
                    Err(e) => warn!("ストアリンク: 配信開始時のカテゴリを引けなかった: {e:#}"),
                }
            }
            "stream.offline" => {
                self.live = false;
                // ピンは配信終了で Twitch が外すので、次の配信へ持ち越さない
                self.pinned = None;
            }
            "channel.update" => {
                let (Some(id), Some(name)) = (
                    event["category_id"].as_str(),
                    event["category_name"].as_str(),
                ) else {
                    warn!("ストアリンク: channel.update にカテゴリが無い: {event}");
                    return;
                };
                let previous = self.category.replace(id.to_string());
                // 不明（起動時に引けなかった）なら変更かどうか判断できないので基準にするだけ
                if !self.live || previous.is_none() || previous.as_deref() == Some(id) {
                    return;
                }
                let category = Category {
                    id: id.to_string(),
                    name: name.to_string(),
                };
                self.publish(actions, &category).await;
            }
            _ => {}
        }
    }

    /// カテゴリの URL を投稿してピン留めする。URL が無いとき、および解決・投稿・
    /// ピン留めのどこかで失敗したときは、前のゲームのリンクを残さないよう前のピンを外す。
    async fn publish<A: StoreLinkActions>(&mut self, actions: &A, category: &Category) {
        let resolved = if category.id.is_empty() {
            Ok(None)
        } else {
            actions.resolve(category).await
        };
        let url = match resolved {
            Ok(Some(url)) => url,
            Ok(None) => return self.unpin_previous(actions).await,
            Err(e) => {
                warn!(
                    "ストアリンク: {} のストア URL を解決できなかった: {e:#}",
                    category.name
                );
                return self.unpin_previous(actions).await;
            }
        };
        let message_id = match actions.post(&url).await {
            Ok(id) => id,
            Err(e) => {
                warn!("ストアリンク: 投稿に失敗した ({url}): {e:#}");
                return self.unpin_previous(actions).await;
            }
        };
        match actions.pin(&message_id).await {
            Ok(()) => {
                info!(
                    "ストアリンク: {} のリンクをピン留めした: {url}",
                    category.name
                );
                self.pinned = Some(message_id);
            }
            Err(e) => {
                warn!("ストアリンク: ピン留めに失敗した ({url}): {e:#}");
                self.unpin_previous(actions).await;
            }
        }
    }

    /// この機能が前にピン留めしたメッセージのピンを外す。外せなければ覚えたままにして、
    /// 次の機会に再び外す。
    async fn unpin_previous<A: StoreLinkActions>(&mut self, actions: &A) {
        let Some(message_id) = self.pinned.take() else {
            return;
        };
        if let Err(e) = actions.unpin(&message_id).await {
            warn!("ストアリンク: ピン外しに失敗した: {e:#}");
            self.pinned = Some(message_id);
        }
    }
}

/// 通知を受け終わる（全ての送り口が捨てられる）まで、順に判定して投稿・ピン留めする。
pub(crate) async fn run<A: StoreLinkActions>(
    actions: A,
    mut notifications: UnboundedReceiver<NotificationEvent>,
) {
    let mut trigger = Trigger::start(&actions).await;
    while let Some(n) = notifications.recv().await {
        trigger.handle(&actions, &n).await;
    }
}

/// 本番の外向き処理。bot のトークンは `read-chat` の共有ストアから取り、401 なら
/// 1 回だけ更新して再試行する（ADR-0021）。
pub(crate) struct HelixActions {
    pub store: SharedStore,
    pub client_id: String,
    pub client_secret: String,
    pub broadcaster_id: String,
    pub bot_id: String,
    pub resolver: StoreLinkResolver,
}

impl StoreLinkActions for HelixActions {
    async fn is_live(&self) -> anyhow::Result<bool> {
        with_shared_token_refresh(
            &self.store,
            &self.client_id,
            &self.client_secret,
            |t| async move { api::is_stream_live(&self.broadcaster_id, &t, &self.client_id).await },
        )
        .await
    }

    async fn current_category(&self) -> anyhow::Result<Category> {
        let found = with_shared_token_refresh(
            &self.store,
            &self.client_id,
            &self.client_secret,
            |t| async move {
                api::get_channel_category(&self.broadcaster_id, &t, &self.client_id).await
            },
        )
        .await?;
        let (id, name) = found.ok_or_else(|| anyhow::anyhow!("チャンネル情報が返らなかった"))?;
        Ok(Category { id, name })
    }

    async fn resolve(&self, category: &Category) -> anyhow::Result<Option<String>> {
        with_shared_token_refresh(
            &self.store,
            &self.client_id,
            &self.client_secret,
            |t| async move {
                self.resolver
                    .resolve(&category.id, &category.name, &t)
                    .await
            },
        )
        .await
    }

    async fn post(&self, message: &str) -> anyhow::Result<String> {
        with_shared_token_refresh(
            &self.store,
            &self.client_id,
            &self.client_secret,
            |t| async move {
                api::send_chat_message(
                    &self.broadcaster_id,
                    &self.bot_id,
                    message,
                    &t,
                    &self.client_id,
                )
                .await
            },
        )
        .await
    }

    async fn pin(&self, message_id: &str) -> anyhow::Result<()> {
        with_shared_token_refresh(
            &self.store,
            &self.client_id,
            &self.client_secret,
            |t| async move {
                api::pin_chat_message(
                    &self.broadcaster_id,
                    &self.bot_id,
                    message_id,
                    &t,
                    &self.client_id,
                )
                .await
            },
        )
        .await
    }

    async fn unpin(&self, message_id: &str) -> anyhow::Result<()> {
        with_shared_token_refresh(
            &self.store,
            &self.client_id,
            &self.client_secret,
            |t| async move {
                api::unpin_chat_message(
                    &self.broadcaster_id,
                    &self.bot_id,
                    message_id,
                    &t,
                    &self.client_id,
                )
                .await
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// 呼び出しを記録する偽の外向き処理。応答は欄ごとに差し替える。
    struct Fake {
        live: Mutex<anyhow::Result<bool>>,
        category: Mutex<anyhow::Result<Category>>,
        /// カテゴリ ID → URL。載っていない ID の解決は失敗にする。
        urls: Mutex<HashMap<String, Option<String>>>,
        fail_post: Mutex<bool>,
        fail_pin: Mutex<bool>,
        fail_unpin: Mutex<bool>,
        /// `resolve` を止めておく関門（遅い IGDB 応答の再現）。
        gate: Option<std::sync::Arc<tokio::sync::Semaphore>>,
        calls: Mutex<Vec<String>>,
    }

    fn cat(id: &str) -> Category {
        Category {
            id: id.to_string(),
            name: format!("{id}-name"),
        }
    }

    impl Fake {
        /// 起動時はオフライン・カテゴリ A。A / B / C には URL があり、N には無い。
        fn new() -> Self {
            let urls = [
                ("A", Some("https://store/a")),
                ("B", Some("https://store/b")),
                ("C", Some("https://store/c")),
                ("N", None),
            ]
            .into_iter()
            .map(|(id, url)| (id.to_string(), url.map(str::to_string)))
            .collect();
            Self {
                live: Mutex::new(Ok(false)),
                category: Mutex::new(Ok(cat("A"))),
                urls: Mutex::new(urls),
                fail_post: Mutex::new(false),
                fail_pin: Mutex::new(false),
                fail_unpin: Mutex::new(false),
                gate: None,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn live(self) -> Self {
            *self.live.lock().unwrap() = Ok(true);
            self
        }

        fn set_category(&self, id: &str) {
            *self.category.lock().unwrap() = Ok(cat(id));
        }

        fn record(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }

        /// 起動時の問い合わせを除いた呼び出し。
        fn calls(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| !c.starts_with("is_live") && !c.starts_with("category"))
                .cloned()
                .collect()
        }
    }

    fn copy<T: Clone>(r: &anyhow::Result<T>) -> anyhow::Result<T> {
        match r {
            Ok(v) => Ok(v.clone()),
            Err(e) => Err(anyhow::anyhow!("{e}")),
        }
    }

    impl StoreLinkActions for Fake {
        async fn is_live(&self) -> anyhow::Result<bool> {
            self.record("is_live".into());
            copy(&self.live.lock().unwrap())
        }

        async fn current_category(&self) -> anyhow::Result<Category> {
            self.record("category".into());
            copy(&self.category.lock().unwrap())
        }

        async fn resolve(&self, category: &Category) -> anyhow::Result<Option<String>> {
            self.record(format!("resolve:{}", category.id));
            if let Some(gate) = &self.gate {
                let _permit = gate.acquire().await.unwrap();
            }
            let found = self.urls.lock().unwrap().get(&category.id).cloned();
            found.ok_or_else(|| anyhow::anyhow!("IGDB が 500 を返した"))
        }

        async fn post(&self, message: &str) -> anyhow::Result<String> {
            self.record(format!("post:{message}"));
            if *self.fail_post.lock().unwrap() {
                anyhow::bail!("投稿に失敗した");
            }
            // 起動時の問い合わせを除いた何件目の呼び出しか（テストの期待値を読みやすくする）
            let n = self.calls().len();
            Ok(format!("m{n}"))
        }

        async fn pin(&self, message_id: &str) -> anyhow::Result<()> {
            self.record(format!("pin:{message_id}"));
            if *self.fail_pin.lock().unwrap() {
                anyhow::bail!("スコープ不足、または bot がモデレーターでない");
            }
            Ok(())
        }

        async fn unpin(&self, message_id: &str) -> anyhow::Result<()> {
            self.record(format!("unpin:{message_id}"));
            if *self.fail_unpin.lock().unwrap() {
                anyhow::bail!("ピン外しに失敗した");
            }
            Ok(())
        }
    }

    fn notification(type_: &str, event: serde_json::Value) -> NotificationEvent {
        NotificationEvent {
            subscription_type: type_.to_string(),
            event,
            received_at: chrono::DateTime::from_timestamp(1, 0).unwrap(),
        }
    }

    fn online(kind: &str) -> NotificationEvent {
        notification(
            "stream.online",
            json!({"broadcaster_user_id": "b1", "type": kind}),
        )
    }

    fn offline() -> NotificationEvent {
        notification("stream.offline", json!({"broadcaster_user_id": "b1"}))
    }

    fn update(id: &str, title: &str) -> NotificationEvent {
        notification(
            "channel.update",
            json!({
                "broadcaster_user_id": "b1",
                "title": title,
                "category_id": id,
                "category_name": format!("{id}-name"),
            }),
        )
    }

    /// 一連の通知を順に処理し、起動時の問い合わせを除いた呼び出しを返す。
    async fn drive(fake: &Fake, events: &[NotificationEvent]) -> Vec<String> {
        let mut t = Trigger::start(fake).await;
        for e in events {
            t.handle(fake, e).await;
        }
        fake.calls()
    }

    #[tokio::test]
    async fn stream_online_posts_and_pins_the_current_category_once() {
        let fake = Fake::new();
        fake.set_category("B");

        let calls = drive(&fake, &[online("live"), update("B", "タイトルだけ変えた")]).await;

        assert_eq!(calls, ["resolve:B", "post:https://store/b", "pin:m2"]);
    }

    #[tokio::test]
    async fn stream_online_that_is_not_live_does_nothing() {
        let fake = Fake::new();

        let calls = drive(&fake, &[online("rerun")]).await;

        assert!(calls.is_empty(), "{calls:?}");
    }

    #[tokio::test]
    async fn category_change_while_live_posts_and_same_category_does_nothing() {
        let fake = Fake::new();

        let calls = drive(
            &fake,
            &[
                online("live"),
                update("A", "タイトル 1"),
                update("B", "タイトル 1"),
                update("B", "タイトル 2"),
            ],
        )
        .await;

        assert_eq!(
            calls,
            [
                "resolve:A",
                "post:https://store/a",
                "pin:m2",
                "resolve:B",
                "post:https://store/b",
                "pin:m5",
            ]
        );
    }

    /// 配信の途中で起動しても、最初の channel.update がタイトルだけの変更なら投稿しない。
    #[tokio::test]
    async fn started_mid_stream_title_only_update_does_nothing() {
        let fake = Fake::new().live();

        let calls = drive(&fake, &[update("A", "タイトルだけ変えた")]).await;

        assert!(calls.is_empty(), "{calls:?}");
    }

    #[tokio::test]
    async fn started_mid_stream_category_change_posts() {
        let fake = Fake::new().live();

        let calls = drive(&fake, &[update("B", "t")]).await;

        assert_eq!(calls, ["resolve:B", "post:https://store/b", "pin:m2"]);
    }

    #[tokio::test]
    async fn category_change_while_offline_does_nothing() {
        let fake = Fake::new();

        let calls = drive(&fake, &[update("B", "t")]).await;

        assert!(calls.is_empty(), "{calls:?}");
    }

    #[tokio::test]
    async fn category_change_after_stream_offline_does_nothing() {
        let fake = Fake::new().live();

        let calls = drive(&fake, &[offline(), update("B", "t")]).await;

        assert!(calls.is_empty(), "{calls:?}");
    }

    #[tokio::test]
    async fn category_without_url_unpins_the_previous_pin() {
        let fake = Fake::new().live();

        let calls = drive(&fake, &[update("B", "t"), update("N", "t")]).await;

        assert_eq!(
            calls,
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:N",
                "unpin:m2",
            ]
        );
    }

    #[tokio::test]
    async fn category_without_url_and_no_previous_pin_does_nothing_else() {
        let fake = Fake::new().live();

        let calls = drive(
            &fake,
            &[update("N", "t"), update("B", "t"), update("N", "t")],
        )
        .await;

        // 最初の N はピンが無いので何も外さない。B のピンは 2 回目の N で外す
        assert_eq!(
            calls,
            [
                "resolve:N",
                "resolve:B",
                "post:https://store/b",
                "pin:m3",
                "resolve:N",
                "unpin:m3",
            ]
        );
    }

    #[tokio::test]
    async fn unpin_happens_only_once_per_pin() {
        let fake = Fake::new().live();

        let calls = drive(
            &fake,
            &[
                update("B", "t"),
                update("N", "t"),
                update("A", "t"),
                update("N", "t"),
            ],
        )
        .await;

        assert_eq!(
            calls,
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:N",
                "unpin:m2",
                "resolve:A",
                "post:https://store/a",
                "pin:m7",
                "resolve:N",
                "unpin:m7",
            ]
        );
    }

    /// カテゴリ未設定（ID が空）へ移ったら URL は無い扱いで、解決せずにピンを外す。
    #[tokio::test]
    async fn empty_category_is_treated_as_no_url() {
        let fake = Fake::new().live();

        let calls = drive(&fake, &[update("B", "t"), update("", "t")]).await;

        assert_eq!(
            calls,
            ["resolve:B", "post:https://store/b", "pin:m2", "unpin:m2"]
        );
    }

    #[tokio::test]
    async fn resolve_failure_does_not_stop_the_next_notification() {
        let fake = Fake::new().live();

        let calls = drive(&fake, &[update("X", "t"), update("B", "t")]).await;

        assert_eq!(
            calls,
            ["resolve:X", "resolve:B", "post:https://store/b", "pin:m3"]
        );
    }

    #[tokio::test]
    async fn post_and_pin_failures_do_not_stop_the_next_notification() {
        let fake = Fake::new().live();
        let mut t = Trigger::start(&fake).await;

        *fake.fail_post.lock().unwrap() = true;
        t.handle(&fake, &update("B", "t")).await;
        *fake.fail_post.lock().unwrap() = false;
        *fake.fail_pin.lock().unwrap() = true;
        t.handle(&fake, &update("C", "t")).await;
        *fake.fail_pin.lock().unwrap() = false;
        t.handle(&fake, &update("A", "t")).await;

        assert_eq!(
            fake.calls(),
            [
                "resolve:B",
                "post:https://store/b",
                "resolve:C",
                "post:https://store/c",
                "pin:m4",
                "resolve:A",
                "post:https://store/a",
                "pin:m7",
            ]
        );
    }

    /// 配信が終わると Twitch がピンを外すので、前の配信のピンは覚えておかない。
    #[tokio::test]
    async fn stream_offline_forgets_the_pin() {
        let fake = Fake::new();
        let mut t = Trigger::start(&fake).await;
        fake.set_category("B");
        t.handle(&fake, &online("live")).await;
        t.handle(&fake, &offline()).await;

        fake.set_category("N");
        t.handle(&fake, &online("live")).await;

        assert_eq!(
            fake.calls(),
            ["resolve:B", "post:https://store/b", "pin:m2", "resolve:N"]
        );
    }

    /// 新しいカテゴリの解決に失敗したら、前のゲームのリンクを残さずピンを外す。
    #[tokio::test]
    async fn resolve_failure_for_a_new_category_unpins_the_previous_pin() {
        let fake = Fake::new().live();

        let calls = drive(&fake, &[update("B", "t"), update("X", "t")]).await;

        assert_eq!(
            calls,
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:X",
                "unpin:m2"
            ]
        );
    }

    #[tokio::test]
    async fn post_failure_for_a_new_category_unpins_the_previous_pin() {
        let fake = Fake::new().live();
        let mut t = Trigger::start(&fake).await;
        t.handle(&fake, &update("B", "t")).await;

        *fake.fail_post.lock().unwrap() = true;
        t.handle(&fake, &update("C", "t")).await;
        *fake.fail_post.lock().unwrap() = false;
        // 外し済みなので、次の URL 無しカテゴリでは何も外さない
        t.handle(&fake, &update("N", "t")).await;

        assert_eq!(
            fake.calls(),
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:C",
                "post:https://store/c",
                "unpin:m2",
                "resolve:N",
            ]
        );
    }

    #[tokio::test]
    async fn pin_failure_for_a_new_category_unpins_the_previous_pin() {
        let fake = Fake::new().live();
        let mut t = Trigger::start(&fake).await;
        t.handle(&fake, &update("B", "t")).await;

        *fake.fail_pin.lock().unwrap() = true;
        t.handle(&fake, &update("C", "t")).await;

        assert_eq!(
            fake.calls(),
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:C",
                "post:https://store/c",
                "pin:m5",
                "unpin:m2",
            ]
        );
    }

    /// 失敗の後のピン外しにも失敗したら、ピンを覚えたままにして次の機会に再び外す。
    #[tokio::test]
    async fn unpin_failure_after_a_failed_publish_keeps_the_pin() {
        let fake = Fake::new().live();
        let mut t = Trigger::start(&fake).await;
        t.handle(&fake, &update("B", "t")).await;

        *fake.fail_unpin.lock().unwrap() = true;
        t.handle(&fake, &update("X", "t")).await;
        *fake.fail_unpin.lock().unwrap() = false;
        t.handle(&fake, &update("N", "t")).await;

        assert_eq!(
            fake.calls(),
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:X",
                "unpin:m2",
                "resolve:N",
                "unpin:m2",
            ]
        );
    }

    /// 外せなかったピンは覚えたままにして、次に URL の無いカテゴリへ移ったとき再び外す。
    #[tokio::test]
    async fn unpin_failure_keeps_the_pin_for_the_next_try() {
        let fake = Fake::new().live();
        let mut t = Trigger::start(&fake).await;
        t.handle(&fake, &update("B", "t")).await;

        *fake.fail_unpin.lock().unwrap() = true;
        t.handle(&fake, &update("N", "t")).await;
        *fake.fail_unpin.lock().unwrap() = false;
        t.handle(&fake, &update("", "t")).await;

        assert_eq!(
            fake.calls(),
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:N",
                "unpin:m2",
                "unpin:m2",
            ]
        );
    }

    /// 起動時に状態を引けなければオフライン・カテゴリ不明で始め、配信開始には反応する。
    #[tokio::test]
    async fn startup_lookup_failures_start_offline_and_unknown() {
        let fake = Fake::new();
        *fake.live.lock().unwrap() = Err(anyhow::anyhow!("Get Streams が 503"));
        *fake.category.lock().unwrap() = Err(anyhow::anyhow!("Get Channel が 503"));
        let mut t = Trigger::start(&fake).await;

        t.handle(&fake, &update("B", "t")).await;
        assert!(fake.calls().is_empty(), "オフライン扱いなので投稿しない");

        fake.set_category("B");
        t.handle(&fake, &online("live")).await;
        assert_eq!(
            fake.calls(),
            ["resolve:B", "post:https://store/b", "pin:m2"]
        );
    }

    /// カテゴリが不明なまま配信中と分かっている場合、最初の channel.update は
    /// 変更かどうか判断できないので基準として覚えるだけにする。
    #[tokio::test]
    async fn unknown_baseline_is_adopted_without_posting() {
        let fake = Fake::new().live();
        *fake.category.lock().unwrap() = Err(anyhow::anyhow!("Get Channel が 503"));
        let mut t = Trigger::start(&fake).await;

        t.handle(&fake, &update("B", "t")).await;
        t.handle(&fake, &update("B", "t2")).await;
        assert!(fake.calls().is_empty(), "{:?}", fake.calls());

        t.handle(&fake, &update("C", "t")).await;
        assert_eq!(
            fake.calls(),
            ["resolve:C", "post:https://store/c", "pin:m2"]
        );
    }

    #[tokio::test]
    async fn stream_online_category_lookup_failure_does_not_stop_the_next_notification() {
        let fake = Fake::new();
        let mut t = Trigger::start(&fake).await;

        *fake.category.lock().unwrap() = Err(anyhow::anyhow!("Get Channel が 503"));
        t.handle(&fake, &online("live")).await;
        t.handle(&fake, &update("B", "t")).await;

        assert_eq!(
            fake.calls(),
            ["resolve:B", "post:https://store/b", "pin:m2"]
        );
    }

    #[tokio::test]
    async fn other_notifications_are_ignored() {
        let fake = Fake::new().live();

        let calls = drive(
            &fake,
            &[
                notification("channel.raid", json!({"viewers": 3})),
                notification("channel.update", json!({"title": "カテゴリ欄なし"})),
            ],
        )
        .await;

        assert!(calls.is_empty(), "{calls:?}");
    }

    /// 解決が止まっていても通知は送り口へ積めて（受信ループを待たせない）、
    /// 解決が進めば積まれた通知を順に処理する。
    #[tokio::test]
    async fn slow_resolution_does_not_block_senders_and_queued_events_follow() {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let mut fake = Fake::new().live();
        fake.gate = Some(gate.clone());
        let fake = std::sync::Arc::new(fake);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let worker = tokio::spawn({
            let fake = ArcFake(fake.clone());
            async move { run(fake, rx).await }
        });

        for e in [update("B", "t"), update("C", "t"), update("A", "t")] {
            tx.send(e).unwrap();
        }
        // 1 件目の解決に入るまで待つ（固定の sleep だと遅い環境で落ちる）
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while fake.calls().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("1 件目の解決に入るはず");
        // 関門を開けるまでは、それ以上進まない
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(fake.calls(), ["resolve:B"], "1 件目の解決で止まっている");

        gate.add_permits(3);
        drop(tx);
        tokio::time::timeout(std::time::Duration::from_secs(5), worker)
            .await
            .expect("送り口が全て捨てられたら終わる")
            .unwrap();
        assert_eq!(
            fake.calls(),
            [
                "resolve:B",
                "post:https://store/b",
                "pin:m2",
                "resolve:C",
                "post:https://store/c",
                "pin:m5",
                "resolve:A",
                "post:https://store/a",
                "pin:m8",
            ]
        );
    }

    /// `run` へ渡すための共有ハンドル。
    struct ArcFake(std::sync::Arc<Fake>);

    impl StoreLinkActions for ArcFake {
        async fn is_live(&self) -> anyhow::Result<bool> {
            self.0.is_live().await
        }
        async fn current_category(&self) -> anyhow::Result<Category> {
            self.0.current_category().await
        }
        async fn resolve(&self, category: &Category) -> anyhow::Result<Option<String>> {
            self.0.resolve(category).await
        }
        async fn post(&self, message: &str) -> anyhow::Result<String> {
            self.0.post(message).await
        }
        async fn pin(&self, message_id: &str) -> anyhow::Result<()> {
            self.0.pin(message_id).await
        }
        async fn unpin(&self, message_id: &str) -> anyhow::Result<()> {
            self.0.unpin(message_id).await
        }
    }
}
