//! プレイ中ゲーム（Twitch カテゴリ）からストア URL を 1 つ決める。
//!
//! 選び方は 対応表（`[[store_link.overrides]]`）→ IGDB の Steam → IGDB の itch.io
//! → 該当なし。IGDB へは Get Games の `igdb_id` を使ってたどる。

use crate::api::{
    get_game_igdb_id_from, HTTP_CLIENT, REQUEST_TIMEOUT, TWITCH_GAMES_API_URL,
    TWITCH_OAUTH2_TOKEN_URL,
};
use crate::settings::StoreLinkOverride;
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const IGDB_GAMES_URL: &str = "https://api.igdb.com/v4/games";

/// ストア URL の解決の失敗。どの段で失敗したかで、bot のトークン更新の対象かが変わる。
#[derive(Debug, thiserror::Error)]
pub(crate) enum ResolveError {
    /// Get Games（bot のユーザートークンで呼ぶ）の失敗。
    #[error("Get Games に失敗した")]
    Games(#[source] reqwest::Error),
    /// IGDB（client_credentials トークンで呼ぶ。トークン取得を含む）の失敗。
    #[error("IGDB の問い合わせに失敗した")]
    Igdb(#[source] reqwest::Error),
}

/// bot のトークンで直りうるのは Get Games の 401 だけ。IGDB 側の 401 は
/// 解決器が自前のトークンを取り直して済ませるので、共有ストアの更新対象にしない。
impl crate::chat::Unauthorized for ResolveError {
    fn is_unauthorized(&self) -> bool {
        match self {
            Self::Games(e) => e.is_unauthorized(),
            Self::Igdb(_) => false,
        }
    }
}

/// IGDB `websites` の種別値。出典: <https://api-docs.igdb.com/#website>
/// （Website Enums: steam = 13, itch = 15）。`category` は deprecated で `type`
/// （Website Type への参照 ID）へ移行中なので、どちらの欄に入っていても拾う。
const IGDB_WEBSITE_STEAM: i64 = 13;
const IGDB_WEBSITE_ITCH: i64 = 15;

/// 期限の少し手前で取り直す余裕。
const TOKEN_EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// IGDB `websites` の 1 要素。
#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Website {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub category: Option<i64>,
    #[serde(default, rename = "type")]
    pub type_: Option<i64>,
}

/// 接続先。テストでローカルの偽サーバへ差し替える継ぎ目。
#[derive(Debug, Clone)]
pub(crate) struct Endpoints {
    pub twitch_games: String,
    pub igdb_games: String,
    pub oauth_token: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            twitch_games: TWITCH_GAMES_API_URL.to_string(),
            igdb_games: IGDB_GAMES_URL.to_string(),
            oauth_token: TWITCH_OAUTH2_TOKEN_URL.to_string(),
        }
    }
}

struct CachedToken {
    value: String,
    expires_at: Instant,
}

/// ストア URL の解決器。IGDB の client_credentials トークンを保持して使い回す。
pub(crate) struct StoreLinkResolver {
    client_id: String,
    client_secret: String,
    overrides: Vec<StoreLinkOverride>,
    endpoints: Endpoints,
    token: Mutex<Option<CachedToken>>,
}

/// 対応表から、カテゴリ名かカテゴリ ID と完全一致する最初の URL を返す。
pub(crate) fn find_override<'a>(
    overrides: &'a [StoreLinkOverride],
    category_id: &str,
    category_name: &str,
) -> Option<&'a str> {
    overrides
        .iter()
        .find(|o| o.game == category_name || o.game == category_id)
        .map(|o| o.url.as_str())
}

/// IGDB の `websites` から Steam、無ければ itch.io の URL を選ぶ。
pub(crate) fn select_store_url(websites: &[Website]) -> Option<String> {
    let pick = |kind: i64| {
        websites
            .iter()
            .find(|w| !w.url.is_empty() && (w.category == Some(kind) || w.type_ == Some(kind)))
            .map(|w| w.url.clone())
    };
    pick(IGDB_WEBSITE_STEAM).or_else(|| pick(IGDB_WEBSITE_ITCH))
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Deserialize)]
struct IgdbGame {
    #[serde(default)]
    websites: Vec<Website>,
}

impl StoreLinkResolver {
    pub(crate) fn new(
        client_id: String,
        client_secret: String,
        overrides: Vec<StoreLinkOverride>,
    ) -> Self {
        Self::with_endpoints(client_id, client_secret, overrides, Endpoints::default())
    }

    pub(crate) fn with_endpoints(
        client_id: String,
        client_secret: String,
        overrides: Vec<StoreLinkOverride>,
        endpoints: Endpoints,
    ) -> Self {
        // url が空の行は空のメッセージを投稿してしまうので、作るときに 1 度だけ警告して捨てる
        let (overrides, empty): (Vec<_>, Vec<_>) =
            overrides.into_iter().partition(|o| !o.url.is_empty());
        for o in &empty {
            log::warn!(
                "ストアリンク: url が空の対応表の行を無視する（game = {:?}）",
                o.game
            );
        }
        Self {
            client_id,
            client_secret,
            overrides,
            endpoints,
            token: Mutex::new(None),
        }
    }

    /// カテゴリからストア URL を 1 つ決める。
    ///
    /// `Ok(Some(url))` = 見つかった、`Ok(None)` = 該当なし、`Err` = 解決に失敗
    /// （HTTP エラーなど。「該当なし」とは区別して返す）。`access_token` は bot の
    /// ユーザートークンで、Get Games の呼び出しに使う。
    pub(crate) async fn resolve(
        &self,
        category_id: &str,
        category_name: &str,
        access_token: &str,
    ) -> Result<Option<String>, ResolveError> {
        if let Some(url) = find_override(&self.overrides, category_id, category_name) {
            return Ok(Some(url.to_string()));
        }
        let Some(igdb_id) = get_game_igdb_id_from(
            &self.endpoints.twitch_games,
            category_id,
            access_token,
            &self.client_id,
        )
        .await
        .map_err(ResolveError::Games)?
        else {
            return Ok(None);
        };
        // IGDB の問い合わせ文へ埋め込むので、数値以外は引かない。
        if igdb_id.parse::<u64>().is_err() {
            return Ok(None);
        }
        let websites = self
            .fetch_websites(&igdb_id)
            .await
            .map_err(ResolveError::Igdb)?;
        Ok(select_store_url(&websites))
    }

    /// IGDB から 1 ゲームの `websites` を引く。401 のときだけトークンを取り直して 1 回再試行する。
    async fn fetch_websites(&self, igdb_id: &str) -> Result<Vec<Website>, reqwest::Error> {
        let query =
            format!("fields websites.url,websites.category,websites.type; where id = {igdb_id};");
        let mut token = self.igdb_token(None).await?;
        let mut retried = false;
        loop {
            let res = HTTP_CLIENT
                .post(&self.endpoints.igdb_games)
                .timeout(REQUEST_TIMEOUT)
                .bearer_auth(&token)
                .header("Client-Id", &self.client_id)
                .body(query.clone())
                .send()
                .await?;
            if res.status() == reqwest::StatusCode::UNAUTHORIZED && !retried {
                retried = true;
                token = self.igdb_token(Some(&token)).await?;
                continue;
            }
            let games: Vec<IgdbGame> = res.error_for_status()?.json().await?;
            return Ok(games.into_iter().flat_map(|g| g.websites).collect());
        }
    }

    /// 有効な IGDB トークンを返す。無い・期限切れ・`rejected` として拒否された
    /// ものなら取り直す（`rejected` が既に別の呼び出しで取り直し済みなら再利用）。
    async fn igdb_token(&self, rejected: Option<&str>) -> Result<String, reqwest::Error> {
        let mut cache = self.token.lock().await;
        if let Some(t) = cache.as_ref() {
            if t.expires_at > Instant::now() && rejected != Some(t.value.as_str()) {
                return Ok(t.value.clone());
            }
        }
        // client_secret は本文で送る。エラー文には URL が付くので、念のため URL ごと落とす。
        let res: TokenResponse = async {
            HTTP_CLIENT
                .post(&self.endpoints.oauth_token)
                .timeout(REQUEST_TIMEOUT)
                .form(&[
                    ("client_id", self.client_id.as_str()),
                    ("grant_type", "client_credentials"),
                    ("client_secret", self.client_secret.as_str()),
                ])
                .send()
                .await?
                .error_for_status()?
                .json()
                .await
        }
        .await
        .map_err(reqwest::Error::without_url)?;
        let lifetime = Duration::from_secs(res.expires_in).saturating_sub(TOKEN_EXPIRY_MARGIN);
        *cache = Some(CachedToken {
            value: res.access_token.clone(),
            expires_at: Instant::now() + lifetime,
        });
        Ok(res.access_token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Unauthorized;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    fn ov(game: &str, url: &str) -> StoreLinkOverride {
        StoreLinkOverride {
            game: game.to_string(),
            url: url.to_string(),
        }
    }

    fn site(url: &str, category: i64) -> Website {
        Website {
            url: url.to_string(),
            category: Some(category),
            type_: None,
        }
    }

    // ---- 純粋関数 ----

    #[test]
    fn override_matches_by_category_name() {
        let o = [ov("Hades", "https://example.com/hades")];
        assert_eq!(
            find_override(&o, "1", "Hades"),
            Some("https://example.com/hades")
        );
    }

    #[test]
    fn override_matches_by_category_id() {
        let o = [ov("32982", "https://example.com/gta")];
        assert_eq!(
            find_override(&o, "32982", "Grand Theft Auto V"),
            Some("https://example.com/gta")
        );
    }

    #[test]
    fn override_requires_exact_match_and_takes_first() {
        let o = [
            ov("hades", "https://example.com/lower"),
            ov("Hades", "https://example.com/first"),
            ov("Hades", "https://example.com/second"),
        ];
        assert_eq!(
            find_override(&o, "1", "Hades"),
            Some("https://example.com/first")
        );
        assert_eq!(find_override(&o, "1", "Hades II"), None);
    }

    #[test]
    fn selects_steam_over_itch() {
        let w = [
            site("https://x.itch.io/g", 15),
            site("https://store.steampowered.com/app/1", 13),
        ];
        assert_eq!(
            select_store_url(&w).as_deref(),
            Some("https://store.steampowered.com/app/1")
        );
    }

    #[test]
    fn selects_itch_when_no_steam() {
        let w = [
            site("https://example.com/", 1),
            site("https://x.itch.io/g", 15),
        ];
        assert_eq!(select_store_url(&w).as_deref(), Some("https://x.itch.io/g"));
    }

    #[test]
    fn selects_nothing_without_steam_or_itch() {
        let w = [
            site("https://example.com/", 1),
            site("https://gog.com/g", 17),
        ];
        assert_eq!(select_store_url(&w), None);
        assert_eq!(select_store_url(&[]), None);
    }

    #[test]
    fn selects_by_type_field_when_category_is_absent() {
        let w = [Website {
            url: "https://store.steampowered.com/app/2".to_string(),
            category: None,
            type_: Some(13),
        }];
        assert_eq!(
            select_store_url(&w).as_deref(),
            Some("https://store.steampowered.com/app/2")
        );
    }

    #[test]
    fn ignores_matching_websites_with_empty_url() {
        let w = [site("", 13), site("https://x.itch.io/g", 15)];
        assert_eq!(select_store_url(&w).as_deref(), Some("https://x.itch.io/g"));
    }

    // ---- ローカルの偽サーバ ----

    #[derive(Debug, Clone)]
    struct Req {
        method: String,
        target: String,
        authorization: String,
        body: String,
    }

    type Handler = Arc<dyn Fn(&Req) -> (u16, String) + Send + Sync>;

    async fn read_req(conn: &mut TcpStream) -> Option<Req> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            conn.read_exact(&mut byte).await.ok()?;
            head.push(byte[0]);
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let mut lines = text.lines();
        let mut first = lines.next()?.split(' ');
        let method = first.next()?.to_string();
        let target = first.next()?.to_string();
        let mut authorization = String::new();
        let mut len = 0usize;
        for line in lines {
            let lower = line.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("content-length:") {
                len = v.trim().parse().unwrap_or(0);
            }
            if lower.starts_with("authorization:") {
                authorization = line["authorization:".len()..].trim().to_string();
            }
        }
        let mut body = vec![0u8; len];
        conn.read_exact(&mut body).await.ok()?;
        Some(Req {
            method,
            target,
            authorization,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }

    /// 受けたリクエストを記録し、`handler` の返す応答を 1 接続 1 リクエストで返す。
    async fn spawn_server(handler: Handler) -> (String, Arc<StdMutex<Vec<Req>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(StdMutex::new(Vec::new()));
        let log2 = Arc::clone(&log);
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let handler = Arc::clone(&handler);
                let log = Arc::clone(&log2);
                tokio::spawn(async move {
                    let Some(req) = read_req(&mut conn).await else {
                        return;
                    };
                    log.lock().unwrap().push(req.clone());
                    let (status, body) = handler(&req);
                    let res = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = conn.write_all(res.as_bytes()).await;
                });
            }
        });
        (base, log)
    }

    fn count(log: &Arc<StdMutex<Vec<Req>>>, prefix: &str) -> usize {
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.target.starts_with(prefix))
            .count()
    }

    fn endpoints(base: &str) -> Endpoints {
        Endpoints {
            twitch_games: format!("{base}/helix/games"),
            igdb_games: format!("{base}/igdb/games"),
            oauth_token: format!("{base}/oauth2/token"),
        }
    }

    /// Helix は `igdb_id` を、IGDB は `websites` を、token は `expires_in` 付きで返す標準の偽 API。
    fn standard_handler(
        igdb_id: &'static str,
        websites: serde_json::Value,
        expires_in: u64,
    ) -> Handler {
        let issued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Arc::new(move |req: &Req| {
            if req.target.starts_with("/oauth2/token") {
                let n = issued.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                return (
                    200,
                    serde_json::json!({"access_token": format!("igdb-tok-{n}"), "expires_in": expires_in})
                        .to_string(),
                );
            }
            if req.target.starts_with("/helix/games") {
                return (
                    200,
                    serde_json::json!({"data": [{"id": "1", "name": "G", "igdb_id": igdb_id}]})
                        .to_string(),
                );
            }
            (
                200,
                serde_json::json!([{"id": 7, "websites": websites}]).to_string(),
            )
        })
    }

    fn resolver(base: &str, overrides: Vec<StoreLinkOverride>) -> StoreLinkResolver {
        StoreLinkResolver::with_endpoints("cid".into(), "sec".into(), overrides, endpoints(base))
    }

    #[tokio::test]
    async fn override_hit_does_not_touch_the_network() {
        let (base, log) = spawn_server(standard_handler("7", serde_json::json!([]), 3600)).await;
        let r = resolver(&base, vec![ov("Hades", "https://example.com/hades")]);

        let got = r.resolve("1", "Hades", "bot-tok").await.unwrap();

        assert_eq!(got.as_deref(), Some("https://example.com/hades"));
        assert!(log.lock().unwrap().is_empty());
    }

    /// url が空の行は無視して（空のメッセージを投稿しない）、IGDB から探す。
    #[tokio::test]
    async fn override_with_empty_url_is_skipped() {
        let websites = serde_json::json!([{"id": 1, "url": "https://x.itch.io/g", "category": 15}]);
        let (base, log) = spawn_server(standard_handler("7", websites, 3600)).await;
        let r = resolver(
            &base,
            vec![ov("Hades", ""), ov("Hades", "https://example.com/hades")],
        );

        assert_eq!(
            r.resolve("1", "Hades", "bot-tok").await.unwrap().as_deref(),
            Some("https://example.com/hades"),
            "空の行を飛ばして次の行が当たる"
        );
        let r = resolver(&base, vec![ov("G", "")]);
        assert_eq!(
            r.resolve("1", "G", "bot-tok").await.unwrap().as_deref(),
            Some("https://x.itch.io/g")
        );
        assert_eq!(count(&log, "/helix/games"), 1);
    }

    #[tokio::test]
    async fn resolves_steam_when_igdb_has_both() {
        let websites = serde_json::json!([
            {"id": 1, "url": "https://x.itch.io/g", "category": 15},
            {"id": 2, "url": "https://store.steampowered.com/app/9", "category": 13},
        ]);
        let (base, log) = spawn_server(standard_handler("7", websites, 3600)).await;
        let r = resolver(&base, vec![]);

        let got = r.resolve("1", "G", "bot-tok").await.unwrap();

        assert_eq!(got.as_deref(), Some("https://store.steampowered.com/app/9"));
        // Helix には bot のトークン、IGDB には取得した client_credentials トークンで問い合わせる。
        let reqs = log.lock().unwrap().clone();
        let helix = reqs
            .iter()
            .find(|r| r.target.starts_with("/helix/games"))
            .unwrap();
        assert!(helix.target.contains("id=1"), "{}", helix.target);
        assert_eq!(helix.authorization, "Bearer bot-tok");
        let igdb = reqs
            .iter()
            .find(|r| r.target.starts_with("/igdb/games"))
            .unwrap();
        assert_eq!(igdb.method, "POST");
        assert_eq!(igdb.authorization, "Bearer igdb-tok-1");
        assert!(igdb.body.contains("where id = 7"), "{}", igdb.body);
    }

    #[tokio::test]
    async fn resolves_itch_when_igdb_has_only_itch() {
        let websites = serde_json::json!([
            {"id": 1, "url": "https://x.itch.io/g", "category": 15},
        ]);
        let (base, _log) = spawn_server(standard_handler("7", websites, 3600)).await;
        let r = resolver(&base, vec![]);

        let got = r.resolve("1", "G", "bot-tok").await.unwrap();

        assert_eq!(got.as_deref(), Some("https://x.itch.io/g"));
    }

    #[tokio::test]
    async fn resolves_none_when_igdb_has_no_store() {
        let websites = serde_json::json!([
            {"id": 1, "url": "https://example.com/", "category": 1},
        ]);
        let (base, _log) = spawn_server(standard_handler("7", websites, 3600)).await;
        let r = resolver(&base, vec![]);

        assert_eq!(r.resolve("1", "G", "bot-tok").await.unwrap(), None);
    }

    #[tokio::test]
    async fn empty_igdb_id_resolves_none_without_querying_igdb() {
        let (base, log) = spawn_server(standard_handler("", serde_json::json!([]), 3600)).await;
        let r = resolver(&base, vec![]);

        assert_eq!(r.resolve("1", "G", "bot-tok").await.unwrap(), None);
        assert_eq!(count(&log, "/igdb/"), 0);
        assert_eq!(count(&log, "/oauth2/"), 0);
    }

    #[tokio::test]
    async fn http_failure_is_an_error_not_none() {
        let handler: Handler = Arc::new(|_| (500, "{}".to_string()));
        let (base, _log) = spawn_server(handler).await;
        let r = resolver(&base, vec![]);

        assert!(r.resolve("1", "G", "bot-tok").await.is_err());
    }

    #[tokio::test]
    async fn igdb_token_is_reused_across_calls() {
        let websites = serde_json::json!([{"id": 1, "url": "https://x.itch.io/g", "category": 15}]);
        let (base, log) = spawn_server(standard_handler("7", websites, 3600)).await;
        let r = resolver(&base, vec![]);

        r.resolve("1", "G", "bot-tok").await.unwrap();
        r.resolve("1", "G", "bot-tok").await.unwrap();

        assert_eq!(count(&log, "/igdb/"), 2);
        assert_eq!(count(&log, "/oauth2/"), 1, "トークンは取り直さないはず");
    }

    #[tokio::test]
    async fn expired_igdb_token_is_refetched() {
        let websites = serde_json::json!([{"id": 1, "url": "https://x.itch.io/g", "category": 15}]);
        // expires_in = 0 は取得直後から期限切れ扱い。
        let (base, log) = spawn_server(standard_handler("7", websites, 0)).await;
        let r = resolver(&base, vec![]);

        r.resolve("1", "G", "bot-tok").await.unwrap();
        r.resolve("1", "G", "bot-tok").await.unwrap();

        assert_eq!(count(&log, "/oauth2/"), 2);
    }

    #[tokio::test]
    async fn igdb_401_refetches_token_once_and_retries() {
        let issued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let handler: Handler = Arc::new(move |req: &Req| {
            if req.target.starts_with("/oauth2/token") {
                let n = issued.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                return (
                    200,
                    serde_json::json!({"access_token": format!("igdb-tok-{n}"), "expires_in": 3600})
                        .to_string(),
                );
            }
            if req.target.starts_with("/helix/games") {
                return (200, r#"{"data":[{"igdb_id":"7"}]}"#.to_string());
            }
            if req.authorization == "Bearer igdb-tok-2" {
                (
                    200,
                    r#"[{"id":7,"websites":[{"url":"https://x.itch.io/g","category":15}]}]"#
                        .to_string(),
                )
            } else {
                (401, "{}".to_string())
            }
        });
        let (base, log) = spawn_server(handler).await;
        let r = resolver(&base, vec![]);

        let got = r.resolve("1", "G", "bot-tok").await.unwrap();

        assert_eq!(got.as_deref(), Some("https://x.itch.io/g"));
        assert_eq!(count(&log, "/oauth2/"), 2);
        assert_eq!(count(&log, "/igdb/"), 2);
    }

    #[tokio::test]
    async fn igdb_persistent_401_retries_only_once() {
        let handler: Handler = Arc::new(|req: &Req| {
            if req.target.starts_with("/oauth2/token") {
                return (200, r#"{"access_token":"t","expires_in":3600}"#.to_string());
            }
            if req.target.starts_with("/helix/games") {
                return (200, r#"{"data":[{"igdb_id":"7"}]}"#.to_string());
            }
            (401, "{}".to_string())
        });
        let (base, log) = spawn_server(handler).await;
        let r = resolver(&base, vec![]);

        let err = r.resolve("1", "G", "bot-tok").await.unwrap_err();
        assert_eq!(count(&log, "/oauth2/"), 2);
        assert_eq!(count(&log, "/igdb/"), 2);
        // IGDB の 401 は bot のトークンでは直らないので、共有ストアの更新対象にしない。
        assert!(!err.is_unauthorized(), "{err:?}");
    }

    #[tokio::test]
    async fn get_games_401_counts_as_unauthorized_for_the_bot_token() {
        let handler: Handler = Arc::new(|_| (401, "{}".to_string()));
        let (base, _log) = spawn_server(handler).await;
        let r = resolver(&base, vec![]);

        let err = r.resolve("1", "G", "bot-tok").await.unwrap_err();

        assert!(err.is_unauthorized(), "{err:?}");
    }

    #[tokio::test]
    async fn igdb_non_401_error_is_an_error() {
        let handler: Handler = Arc::new(|req: &Req| {
            if req.target.starts_with("/oauth2/token") {
                return (200, r#"{"access_token":"t","expires_in":3600}"#.to_string());
            }
            if req.target.starts_with("/helix/games") {
                return (200, r#"{"data":[{"igdb_id":"7"}]}"#.to_string());
            }
            (400, "{}".to_string())
        });
        let (base, log) = spawn_server(handler).await;
        let r = resolver(&base, vec![]);

        let err = r.resolve("1", "G", "bot-tok").await.unwrap_err();

        assert!(!err.is_unauthorized(), "{err:?}");
        assert_eq!(count(&log, "/igdb/"), 1, "400 では再試行しない");
    }

    #[tokio::test]
    async fn token_response_without_expires_in_is_an_error() {
        let handler: Handler = Arc::new(|req: &Req| {
            if req.target.starts_with("/oauth2/token") {
                return (200, r#"{"access_token":"t"}"#.to_string());
            }
            (200, r#"{"data":[{"igdb_id":"7"}]}"#.to_string())
        });
        let (base, log) = spawn_server(handler).await;
        let r = resolver(&base, vec![]);

        assert!(r.resolve("1", "G", "bot-tok").await.is_err());
        assert_eq!(count(&log, "/igdb/"), 0);
    }

    /// read-chat の経路（共有ストア越しのトークン更新）でも、IGDB が 401 を返し続けるだけでは
    /// bot のトークンを更新しない（更新すれば本物の Twitch へ行き、ストアの値が変わる）。
    #[tokio::test]
    async fn persistent_igdb_401_does_not_refresh_the_bot_token() {
        use crate::store_link_trigger::{Category, HelixActions, StoreLinkActions};
        let handler: Handler = Arc::new(|req: &Req| {
            if req.target.starts_with("/oauth2/token") {
                return (200, r#"{"access_token":"t","expires_in":3600}"#.to_string());
            }
            if req.target.starts_with("/helix/games") {
                return (200, r#"{"data":[{"igdb_id":"7"}]}"#.to_string());
            }
            (401, "{}".to_string())
        });
        let (base, log) = spawn_server(handler).await;
        let dir = tempfile::tempdir().unwrap();
        crate::store::save_tokens(dir.path(), "data.json", "old".into(), "refresh".into()).unwrap();
        let store = Arc::new(tokio::sync::Mutex::new(
            crate::store::Store::new(dir.path(), "data.json").unwrap(),
        ));
        let actions = HelixActions {
            store: Arc::clone(&store),
            client_id: "cid".into(),
            client_secret: "sec".into(),
            broadcaster_id: "b1".into(),
            bot_id: "u1".into(),
            resolver: resolver(&base, vec![]),
        };
        let category = Category {
            id: "1".into(),
            name: "G".into(),
        };

        assert!(actions.resolve(&category).await.is_err());

        assert_eq!(count(&log, "/helix/games"), 1, "解決全体をやり直さない");
        assert_eq!(store.lock().await.access_token(), "old");
    }

    const SECRET: &str = "s3cr3t-do-not-log";

    /// client_secret はリクエストの本文で送り、URL（ログに出るエラー文に含まれうる）には載せない。
    #[tokio::test]
    async fn client_secret_is_sent_in_the_body_not_the_url() {
        let websites = serde_json::json!([{"id": 1, "url": "https://x.itch.io/g", "category": 15}]);
        let (base, log) = spawn_server(standard_handler("7", websites, 3600)).await;
        let r = StoreLinkResolver::with_endpoints(
            "cid".into(),
            SECRET.into(),
            vec![],
            endpoints(&base),
        );

        r.resolve("1", "G", "bot-tok").await.unwrap();

        let reqs = log.lock().unwrap().clone();
        let token = reqs
            .iter()
            .find(|r| r.target.starts_with("/oauth2/token"))
            .unwrap();
        assert_eq!(token.method, "POST");
        assert!(!token.target.contains(SECRET), "{}", token.target);
        assert!(token.body.contains(SECRET), "{}", token.body);
        assert!(
            token.body.contains("grant_type=client_credentials"),
            "{}",
            token.body
        );
        assert!(token.body.contains("client_id=cid"), "{}", token.body);
    }

    #[tokio::test]
    async fn token_request_failure_does_not_put_the_secret_in_the_error() {
        let handler: Handler = Arc::new(|req: &Req| {
            if req.target.starts_with("/oauth2/token") {
                return (500, "{}".to_string());
            }
            (200, r#"{"data":[{"igdb_id":"7"}]}"#.to_string())
        });
        let (base, _log) = spawn_server(handler).await;
        let r = StoreLinkResolver::with_endpoints(
            "cid".into(),
            SECRET.into(),
            vec![],
            endpoints(&base),
        );

        let err = r.resolve("1", "G", "bot-tok").await.unwrap_err();

        let shown = format!("{:#}", anyhow::Error::new(err));
        assert!(!shown.contains(SECRET), "{shown}");
        assert!(!shown.contains("/oauth2/token"), "URL ごと落とす: {shown}");
    }
}
