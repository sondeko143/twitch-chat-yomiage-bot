use axum::http::{HeaderMap, HeaderValue};
use const_format::formatcp;
use lazy_static::lazy_static;
use serde::{Deserialize, Serialize};

lazy_static! {
    /// プロセス全体で使い回す HTTP クライアント。呼び出しごとに新規生成すると
    /// DNS+TLS ハンドシェイクを払い直すため、コネクションプール/keep-alive を
    /// 共有して再利用する。
    pub(crate) static ref HTTP_CLIENT: reqwest::Client = build_http_client(TWITCH_API_HOST);
}

/// 共有 HTTP クライアントを組む。`retry_host` は張り直しを許すホスト。
///
/// プールに残った keep-alive 接続は、こちらが次に使う前にサーバ/経路側から
/// 破棄されうる（`show-chatters --interval` のように tick 間で接続が寝る使い方だと
/// 顕著）。死んだ接続へ書いた結果は RST（Windows なら os error 10054）か応答前の
/// EOF として返るが、hyper がリクエストを取り戻せるのは「送出前に落ちた」場合だけ
/// なので、この経路は自動で張り直されない。reqwest 既定のリトライも HTTP/2 の
/// GOAWAY/REFUSED_STREAM 専用で、`http2` feature 無しの本ビルドでは働かない。
fn build_http_client<H>(retry_host: H) -> reqwest::Client
where
    H: for<'a> PartialEq<&'a str> + Send + Sync + 'static,
{
    reqwest::Client::builder()
        .retry(
            reqwest::retry::for_host(retry_host)
                .max_retries_per_request(1)
                .classify_fn(|req_rep| {
                    // 応答が返らなかった GET だけを 1 回張り直す。GET は副作用が無く
                    // 2 度届いても害が無い一方、応答が無い以上呼び出し元は何も得て
                    // いない。POST（ban / eventsub 購読）は二重適用になるので対象外。
                    let retryable =
                        *req_rep.method() == reqwest::Method::GET && req_rep.status().is_none();
                    if retryable {
                        req_rep.retryable()
                    } else {
                        req_rep.success()
                    }
                }),
        )
        .build()
        .expect("HTTP クライアントの構築に失敗した")
}

const TWITCH_API_HOST: &str = "api.twitch.tv";
pub(crate) const TWITCH_USERS_API_URL: &str = formatcp!("https://{}/helix/users", TWITCH_API_HOST);
const TWITCH_BANS_API_URL: &str = formatcp!("https://{}/helix/moderation/bans", TWITCH_API_HOST);
const TWITCH_CHATTERS_API_URL: &str = formatcp!("https://{}/helix/chat/chatters", TWITCH_API_HOST);
pub(crate) const TWITCH_GAMES_API_URL: &str = formatcp!("https://{}/helix/games", TWITCH_API_HOST);
const TWITCH_CHAT_MESSAGES_API_URL: &str =
    formatcp!("https://{}/helix/chat/messages", TWITCH_API_HOST);
const TWITCH_CHAT_PINS_API_URL: &str = formatcp!("https://{}/helix/chat/pins", TWITCH_API_HOST);
const TWITCH_CHANNELS_API_URL: &str = formatcp!("https://{}/helix/channels", TWITCH_API_HOST);
const TWITCH_STREAMS_API_URL: &str = formatcp!("https://{}/helix/streams", TWITCH_API_HOST);
const TWITCH_FOLLOWED_API_URL: &str =
    formatcp!("https://{}/helix/channels/followed", TWITCH_API_HOST);
const TWITCH_SUB_EVENT_API_URL: &str =
    formatcp!("https://{}/helix/eventsub/subscriptions", TWITCH_API_HOST);
const TWITCH_ID_HOST: &str = "id.twitch.tv";
pub(crate) const TWITCH_OAUTH2_TOKEN_URL: &str =
    formatcp!("https://{}/oauth2/token", TWITCH_ID_HOST);
pub const TWITCH_OAUTH2_AUTHZ_URL: &str = formatcp!("https://{}/oauth2/authorize", TWITCH_ID_HOST);

#[derive(Serialize, Deserialize, Debug)]
pub struct User {
    pub data: Vec<UserData>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct UserData {
    pub id: String,
    pub login: String,
    pub display_name: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub broadcaster_type: String,
    pub description: String,
    pub email: Option<String>,
    pub created_at: String,
}

/// 1 回の要求に許す時間。応答しない接続で呼び出しが居座らないようにする。
pub(crate) const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub async fn get_user(
    username: &str,
    access_token: &str,
    client_id: &str,
) -> Result<User, reqwest::Error> {
    get_user_from(
        TWITCH_USERS_API_URL,
        REQUEST_TIMEOUT,
        username,
        access_token,
        client_id,
    )
    .await
}

/// [`get_user`] の接続先・タイムアウトを差し替えられる版（テスト用の継ぎ目）。
pub(crate) async fn get_user_from(
    url: &str,
    timeout: std::time::Duration,
    username: &str,
    access_token: &str,
    client_id: &str,
) -> Result<User, reqwest::Error> {
    let headers = auth_headers(access_token, client_id);
    let res: User = HTTP_CLIENT
        .get(url)
        .timeout(timeout)
        .headers(headers)
        .query(&[("login", username)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(res)
}

#[derive(Serialize, Deserialize)]
struct RefreshToken {
    access_token: String,
    refresh_token: String,
}

pub async fn get_tokens_by_refresh(
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<(String, String), reqwest::Error> {
    let res: RefreshToken = HTTP_CLIENT
        .post(TWITCH_OAUTH2_TOKEN_URL)
        .timeout(REQUEST_TIMEOUT)
        .form(&[
            ("refresh_token", refresh_token),
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("client_secret", client_secret),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    Ok((res.access_token, res.refresh_token))
}

#[derive(Serialize, Deserialize)]
struct AccessToken {
    access_token: String,
    refresh_token: String,
}

pub async fn get_tokens_by_code(
    redirect_uri: &str,
    code: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<(String, String), reqwest::Error> {
    let res: AccessToken = HTTP_CLIENT
        .post(TWITCH_OAUTH2_TOKEN_URL)
        .form(&[
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("grant_type", "authorization_code"),
            ("client_secret", client_secret),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    Ok((res.access_token, res.refresh_token))
}

#[derive(Deserialize, Serialize)]
struct Ban<'a> {
    #[serde(borrow)]
    data: BanData<'a>,
}

#[derive(Serialize, Deserialize)]
struct BanData<'a> {
    user_id: &'a str,
    reason: &'a str,
}

pub async fn ban_user(
    operator_id: &str,
    banned_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<String, reqwest::Error> {
    let headers = auth_headers(access_token, client_id);
    let ban = Ban {
        data: BanData {
            user_id: banned_id,
            reason: "bot",
        },
    };
    let res = HTTP_CLIENT
        .post(TWITCH_BANS_API_URL)
        .headers(headers)
        .query(&[
            ("broadcaster_id", operator_id),
            ("moderator_id", operator_id),
        ])
        .json(&ban)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(res)
}

#[derive(Deserialize, Serialize)]
pub struct Chatters {
    pub data: Vec<Chatter>,
}

#[derive(Serialize, Deserialize)]
pub struct Chatter {
    pub user_id: String,
    pub user_login: String,
    pub user_name: String,
}

/// Get Chatters の 1 ページ分。`pagination.cursor` が無ければ最終ページ。
#[derive(Deserialize)]
struct ChattersPage {
    data: Vec<Chatter>,
    #[serde(default)]
    pagination: Option<Pagination>,
}

/// Get Chatters の 1 ページあたりの最大件数（Twitch の上限）。
const CHATTERS_PAGE_SIZE: &str = "1000";

/// `pagination.cursor` が返る限り `after` を付けて辿り、全員を集める。
pub async fn get_chatters(
    broadcaster_id: &str,
    operator_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<Chatters, reqwest::Error> {
    get_chatters_from(
        TWITCH_CHATTERS_API_URL,
        broadcaster_id,
        operator_id,
        access_token,
        client_id,
    )
    .await
}

async fn get_chatters_from(
    url: &str,
    broadcaster_id: &str,
    operator_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<Chatters, reqwest::Error> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut query = vec![
            ("broadcaster_id", broadcaster_id),
            ("moderator_id", operator_id),
            ("first", CHATTERS_PAGE_SIZE),
        ];
        if let Some(cursor) = after.as_deref() {
            query.push(("after", cursor));
        }
        let page: ChattersPage = HTTP_CLIENT
            .get(url)
            .headers(auth_headers(access_token, client_id))
            .query(&query)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        all.extend(page.data);
        match page.pagination.and_then(|p| p.cursor) {
            Some(cursor) if !cursor.is_empty() && after.as_deref() != Some(cursor.as_str()) => {
                after = Some(cursor);
            }
            _ => return Ok(Chatters { data: all }),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Pagination {
    pub cursor: Option<String>,
}
#[derive(Deserialize, Serialize)]
pub struct Followeds {
    pub data: Vec<Followed>,
    pub pagination: Pagination,
}

#[derive(Serialize, Deserialize)]
pub struct Followed {
    pub broadcaster_id: String,
    pub broadcaster_login: String,
    pub broadcaster_name: String,
}

pub async fn get_followed(
    user_id: &str,
    first: &i64,
    after: &str,
    access_token: &str,
    client_id: &str,
) -> Result<Followeds, reqwest::Error> {
    let headers = auth_headers(access_token, client_id);
    let first_s = first.to_string();
    let queries = match after.is_empty() {
        true => vec![("user_id", user_id), ("first", first_s.as_str())],
        false => vec![
            ("user_id", user_id),
            ("first", first_s.as_str()),
            ("after", after),
        ],
    };
    let res: Followeds = HTTP_CLIENT
        .get(TWITCH_FOLLOWED_API_URL)
        .headers(headers)
        .query(&queries)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(res)
}

/// Get Games の応答のうち使う部分。
#[derive(Deserialize)]
struct GamesResponse {
    #[serde(default)]
    data: Vec<GameData>,
}

#[derive(Deserialize)]
struct GameData {
    /// IGDB 上の ID。IGDB に載っていないカテゴリでは空文字列。
    #[serde(default)]
    igdb_id: String,
}

/// カテゴリ ID（Get Games の `id`）に対応する IGDB の ID を引く。
/// カテゴリが無い、または `igdb_id` が空なら `None`。
pub(crate) async fn get_game_igdb_id_from(
    url: &str,
    category_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<Option<String>, reqwest::Error> {
    let res: GamesResponse = HTTP_CLIENT
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .headers(auth_headers(access_token, client_id))
        .query(&[("id", category_id)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(res
        .data
        .into_iter()
        .map(|g| g.igdb_id)
        .find(|id| !id.is_empty()))
}

#[derive(Deserialize)]
struct ChannelsResponse {
    #[serde(default)]
    data: Vec<ChannelData>,
}

#[derive(Deserialize)]
struct ChannelData {
    #[serde(default)]
    game_id: String,
    #[serde(default)]
    game_name: String,
}

/// Get Channel Information で配信者の今のカテゴリ（ID, 名前）を引く。
/// カテゴリ未設定なら ID は空文字列。チャンネルが返らなければ `None`。
pub(crate) async fn get_channel_category(
    broadcaster_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<Option<(String, String)>, reqwest::Error> {
    get_channel_category_from(
        TWITCH_CHANNELS_API_URL,
        broadcaster_id,
        access_token,
        client_id,
    )
    .await
}

async fn get_channel_category_from(
    url: &str,
    broadcaster_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<Option<(String, String)>, reqwest::Error> {
    let res: ChannelsResponse = HTTP_CLIENT
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .headers(auth_headers(access_token, client_id))
        .query(&[("broadcaster_id", broadcaster_id)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(res
        .data
        .into_iter()
        .next()
        .map(|c| (c.game_id, c.game_name)))
}

#[derive(Deserialize)]
struct StreamsResponse {
    #[serde(default)]
    data: Vec<StreamData>,
}

#[derive(Deserialize)]
struct StreamData {
    #[serde(default, rename = "type")]
    type_: String,
}

/// Get Streams で配信者が今配信中（`type` が `live`）かを調べる。
pub(crate) async fn is_stream_live(
    broadcaster_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<bool, reqwest::Error> {
    is_stream_live_from(
        TWITCH_STREAMS_API_URL,
        broadcaster_id,
        access_token,
        client_id,
    )
    .await
}

async fn is_stream_live_from(
    url: &str,
    broadcaster_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<bool, reqwest::Error> {
    let res: StreamsResponse = HTTP_CLIENT
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .headers(auth_headers(access_token, client_id))
        .query(&[("user_id", broadcaster_id)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(res.data.iter().any(|s| s.type_ == "live"))
}

#[derive(Serialize, Debug, PartialEq)]
pub struct EventSubSubscription {
    #[serde(rename = "type")]
    pub type_: &'static str,
    pub version: &'static str,
    pub condition: serde_json::Value,
    pub transport: EventSubTransport,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct EventSubTransport {
    pub method: &'static str,
    pub session_id: String,
}

/// セッション開始時に購読する EventSub の一覧を組む。
///
/// `broadcaster_id` は設定の `channel` から解決した配信者の ID、`bot_id` は bot
/// アカウントの ID（moderator / 読み取りユーザ）。`store_link` が真なら、ストアリンクの
/// きっかけ（配信の開始・終了、カテゴリの変更）も購読する。
pub fn desired_subscriptions(
    broadcaster_id: &str,
    bot_id: &str,
    session_id: &str,
    store_link: bool,
) -> Vec<EventSubSubscription> {
    let transport = || EventSubTransport {
        method: "websocket",
        session_id: session_id.to_string(),
    };
    let mut subs = vec![
        EventSubSubscription {
            type_: "channel.follow",
            version: "2",
            condition: serde_json::json!({
                "broadcaster_user_id": broadcaster_id,
                "moderator_user_id": bot_id,
            }),
            transport: transport(),
        },
        EventSubSubscription {
            type_: "channel.raid",
            version: "1",
            condition: serde_json::json!({ "to_broadcaster_user_id": broadcaster_id }),
            transport: transport(),
        },
        EventSubSubscription {
            type_: "channel.chat.notification",
            version: "1",
            condition: serde_json::json!({
                "broadcaster_user_id": broadcaster_id,
                "user_id": bot_id,
            }),
            transport: transport(),
        },
    ];
    if store_link {
        // stream.offline は「配信中か」を追うためだけに購読する（オフライン中の
        // channel.update では投稿しない）。
        for (type_, version) in [
            ("stream.online", "1"),
            ("channel.update", "2"),
            ("stream.offline", "1"),
        ] {
            subs.push(EventSubSubscription {
                type_,
                version,
                condition: serde_json::json!({ "broadcaster_user_id": broadcaster_id }),
                transport: transport(),
            });
        }
    }
    subs
}

pub async fn sub_event(
    sub: &EventSubSubscription,
    access_token: &str,
    client_id: &str,
) -> Result<String, reqwest::Error> {
    let headers = auth_headers(access_token, client_id);
    let res = HTTP_CLIENT
        .post(TWITCH_SUB_EVENT_API_URL)
        .headers(headers)
        .json(sub)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(res)
}

/// Send Chat Message / Pin / Unpin の失敗。401 / 403 は呼び出し側が
/// 「スコープ不足、または bot がモデレーターでない」と分かるよう別枠にする。
#[derive(Debug, thiserror::Error)]
pub(crate) enum HelixWriteError {
    #[error("HTTP {0}: スコープ不足、または bot がモデレーターでない")]
    AuthRejected(u16),
    #[error("HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("メッセージが送られなかった (code={code}, message={message})")]
    Dropped { code: String, message: String },
    #[error("投稿の応答に data が無い")]
    EmptyResponse,
    #[error(transparent)]
    Request(#[from] reqwest::Error),
}

/// 401 はトークン切れでも返るので、共有ストアのトークン更新（1 回まで）の対象にする。
/// 403 は更新しても直らないので対象外。
impl crate::chat::Unauthorized for HelixWriteError {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::AuthRejected(401))
    }
}

/// 2xx 以外を `HelixWriteError` にして返す。
async fn check_write_status(res: reqwest::Response) -> Result<reqwest::Response, HelixWriteError> {
    let status = res.status();
    if status.is_success() {
        return Ok(res);
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(HelixWriteError::AuthRejected(status.as_u16()));
    }
    let body = res.text().await.unwrap_or_default();
    Err(HelixWriteError::Status {
        status: status.as_u16(),
        body,
    })
}

#[derive(Serialize)]
struct SendChatMessageBody<'a> {
    broadcaster_id: &'a str,
    sender_id: &'a str,
    message: &'a str,
}

#[derive(Deserialize)]
struct SendChatMessageResponse {
    #[serde(default)]
    data: Vec<SentMessage>,
}

#[derive(Deserialize)]
struct SentMessage {
    message_id: String,
    is_sent: bool,
    #[serde(default)]
    drop_reason: Option<DropReason>,
}

#[derive(Deserialize)]
struct DropReason {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

/// bot アカウントで本文を投稿し、送られたメッセージの ID を返す。
/// `is_sent` が false（Twitch が捨てた）ならエラー。
pub(crate) async fn send_chat_message(
    broadcaster_id: &str,
    sender_id: &str,
    message: &str,
    access_token: &str,
    client_id: &str,
) -> Result<String, HelixWriteError> {
    send_chat_message_to(
        TWITCH_CHAT_MESSAGES_API_URL,
        broadcaster_id,
        sender_id,
        message,
        access_token,
        client_id,
    )
    .await
}

async fn send_chat_message_to(
    url: &str,
    broadcaster_id: &str,
    sender_id: &str,
    message: &str,
    access_token: &str,
    client_id: &str,
) -> Result<String, HelixWriteError> {
    let res = HTTP_CLIENT
        .post(url)
        .timeout(REQUEST_TIMEOUT)
        .headers(auth_headers(access_token, client_id))
        .json(&SendChatMessageBody {
            broadcaster_id,
            sender_id,
            message,
        })
        .send()
        .await?;
    let parsed: SendChatMessageResponse = check_write_status(res).await?.json().await?;
    let sent = parsed
        .data
        .into_iter()
        .next()
        .ok_or(HelixWriteError::EmptyResponse)?;
    if sent.is_sent {
        return Ok(sent.message_id);
    }
    let reason = sent.drop_reason.unwrap_or(DropReason {
        code: "unknown".to_string(),
        message: String::new(),
    });
    Err(HelixWriteError::Dropped {
        code: reason.code,
        message: reason.message,
    })
}

/// 投稿済みメッセージをピン留めする（`duration_seconds` は付けない）。
pub(crate) async fn pin_chat_message(
    broadcaster_id: &str,
    moderator_id: &str,
    message_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<(), HelixWriteError> {
    pins_request(
        reqwest::Method::PUT,
        TWITCH_CHAT_PINS_API_URL,
        [broadcaster_id, moderator_id, message_id],
        access_token,
        client_id,
    )
    .await
}

/// ピン留めを外す。
pub(crate) async fn unpin_chat_message(
    broadcaster_id: &str,
    moderator_id: &str,
    message_id: &str,
    access_token: &str,
    client_id: &str,
) -> Result<(), HelixWriteError> {
    pins_request(
        reqwest::Method::DELETE,
        TWITCH_CHAT_PINS_API_URL,
        [broadcaster_id, moderator_id, message_id],
        access_token,
        client_id,
    )
    .await
}

async fn pins_request(
    method: reqwest::Method,
    url: &str,
    [broadcaster_id, moderator_id, message_id]: [&str; 3],
    access_token: &str,
    client_id: &str,
) -> Result<(), HelixWriteError> {
    let res = HTTP_CLIENT
        .request(method, url)
        .timeout(REQUEST_TIMEOUT)
        .headers(auth_headers(access_token, client_id))
        .query(&[
            ("broadcaster_id", broadcaster_id),
            ("moderator_id", moderator_id),
            ("message_id", message_id),
        ])
        .send()
        .await?;
    check_write_status(res).await?;
    Ok(())
}

fn auth_headers(access_token: &str, client_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.append(
        "Authorization",
        format!("Bearer {access_token}")
            .parse::<HeaderValue>()
            .unwrap(),
    );
    headers.append("Client-Id", client_id.parse::<HeaderValue>().unwrap());
    headers
}

#[cfg(test)]
mod tests {
    use super::{
        build_http_client, desired_subscriptions, get_channel_category_from, get_chatters_from,
        get_user_from, is_stream_live_from, pins_request, send_chat_message_to, HelixWriteError,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const OK_RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";

    /// リクエストのヘッダ終端まで読み進める。EOF に当たったら false。
    async fn read_request(conn: &mut TcpStream) -> bool {
        let mut seen: Vec<u8> = Vec::new();
        let mut byte = [0u8; 1];
        while conn.read_exact(&mut byte).await.is_ok() {
            seen.push(byte[0]);
            if seen.ends_with(b"\r\n\r\n") {
                return true;
            }
        }
        false
    }

    /// `kill_nth` 番目（0 始まり）のリクエストにだけ応答せず接続を切る HTTP サーバ。
    /// ピアが接続を捨てた状態を、接続の再利用有無に依らず再現する。
    async fn serve(listener: TcpListener, kill_nth: usize) {
        let seen = Arc::new(AtomicUsize::new(0));
        while let Ok((mut conn, _)) = listener.accept().await {
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                while read_request(&mut conn).await {
                    if seen.fetch_add(1, Ordering::SeqCst) == kill_nth {
                        return;
                    }
                    if conn.write_all(OK_RESPONSE).await.is_err() {
                        return;
                    }
                }
            });
        }
    }

    /// テストがハングしないよう、全ての待ちに上限を付ける。
    async fn within<F: std::future::Future>(what: &str, fut: F) -> F::Output {
        match tokio::time::timeout(Duration::from_secs(5), fut).await {
            Ok(v) => v,
            Err(_) => panic!("{what} が 5 秒以内に決着しなかった"),
        }
    }

    #[tokio::test]
    async fn retries_a_get_whose_connection_the_peer_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(serve(listener, 1));
        let client = build_http_client(addr.ip().to_string());
        let url = format!("http://{addr}/");

        // ボディまで読み切らないと接続がプールへ戻らない。
        let first = within("1 回目の GET", client.get(&url).send())
            .await
            .expect("1 回目は成功するはず");
        assert!(first.status().is_success());
        within("1 回目のボディ読み", first.text()).await.unwrap();

        let second = within("2 回目の GET", client.get(&url).send()).await;

        assert!(
            second.is_ok(),
            "接続を切られた GET は張り直して成功するはず: {:?}",
            second.err()
        );
    }

    #[tokio::test]
    async fn does_not_retry_a_post_whose_connection_the_peer_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(serve(listener, 0));
        let client = build_http_client(addr.ip().to_string());

        let sent = within(
            "POST",
            client.post(format!("http://{addr}/")).body("{}").send(),
        )
        .await;

        assert!(
            sent.is_err(),
            "副作用のある POST は張り直さずエラーを返すはず"
        );
    }

    /// リクエスト行（`GET /path?query HTTP/1.1`）を返しつつヘッダ終端まで読む。
    async fn read_request_line(conn: &mut TcpStream) -> Option<String> {
        let mut seen: Vec<u8> = Vec::new();
        let mut byte = [0u8; 1];
        while conn.read_exact(&mut byte).await.is_ok() {
            seen.push(byte[0]);
            if seen.ends_with(b"\r\n\r\n") {
                let text = String::from_utf8_lossy(&seen).into_owned();
                return text.lines().next().map(str::to_string);
            }
        }
        None
    }

    /// `after` の値に応じたページを返す Get Chatters のモック。受けたリクエスト行を記録する。
    async fn serve_chatters_pages(
        listener: TcpListener,
        pages: Vec<(Option<&'static str>, serde_json::Value)>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        while let Ok((mut conn, _)) = listener.accept().await {
            let pages = pages.clone();
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                while let Some(line) = read_request_line(&mut conn).await {
                    log.lock().unwrap().push(line.clone());
                    let after = line
                        .split(['?', '&', ' '])
                        .find_map(|kv| kv.strip_prefix("after="))
                        .map(str::to_string);
                    let body = pages
                        .iter()
                        .find(|(key, _)| key.map(str::to_string) == after)
                        .map(|(_, body)| body.to_string())
                        .unwrap_or_else(|| "{}".to_string());
                    let res = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    if conn.write_all(res.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    }

    fn chatter_json(login: &str) -> serde_json::Value {
        json!({"user_id": format!("{login}-id"), "user_login": login, "user_name": login})
    }

    #[tokio::test]
    async fn get_chatters_follows_cursor_across_pages_and_collects_everyone() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pages = vec![
            (
                None,
                json!({"data": [chatter_json("a"), chatter_json("b")], "pagination": {"cursor": "c1"}}),
            ),
            (
                Some("c1"),
                json!({"data": [chatter_json("c")], "pagination": {"cursor": "c2"}}),
            ),
            (
                Some("c2"),
                json!({"data": [chatter_json("d")], "pagination": {}}),
            ),
        ];
        let _server = tokio::spawn(serve_chatters_pages(listener, pages, Arc::clone(&log)));

        let got = within(
            "get_chatters",
            get_chatters_from(&format!("http://{addr}/"), "b1", "m1", "tok", "cid"),
        )
        .await
        .unwrap();

        let logins: Vec<_> = got.data.iter().map(|c| c.user_login.as_str()).collect();
        assert_eq!(logins, ["a", "b", "c", "d"]);
        let requests = log.lock().unwrap().clone();
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(!requests[0].contains("after="), "{}", requests[0]);
        assert!(requests[1].contains("after=c1"), "{}", requests[1]);
        assert!(requests[2].contains("after=c2"), "{}", requests[2]);
    }

    #[tokio::test]
    async fn get_chatters_single_page_without_pagination_field_makes_one_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pages = vec![(None, json!({"data": [chatter_json("a")]}))];
        let _server = tokio::spawn(serve_chatters_pages(listener, pages, Arc::clone(&log)));

        let got = within(
            "get_chatters",
            get_chatters_from(&format!("http://{addr}/"), "b1", "m1", "tok", "cid"),
        )
        .await
        .unwrap();

        assert_eq!(got.data.len(), 1);
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn get_user_times_out_when_the_server_never_responds() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // 受け付けるだけで応答しない。接続は握ったままにする。
        let _server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((conn, _)) = listener.accept().await {
                held.push(conn);
            }
        });

        let got = within(
            "get_user",
            get_user_from(
                &format!("http://{addr}/"),
                Duration::from_millis(100),
                "login",
                "tok",
                "cid",
            ),
        )
        .await;

        let err = got.expect_err("応答が無ければタイムアウトするはず");
        assert!(err.is_timeout(), "{err:?}");
    }

    /// ストアリンク有効時は従来の 3 種の後ろに、配信の開始・終了とチャンネル情報の更新が足される。
    #[test]
    fn store_link_adds_stream_online_offline_and_channel_update() {
        let base = desired_subscriptions("chan1", "bot1", "sess", false);
        let subs = desired_subscriptions("chan1", "bot1", "sess", true);

        assert_eq!(subs[..base.len()], base[..]);
        let added: Vec<_> = subs[base.len()..]
            .iter()
            .map(|s| (s.type_, s.version, s.condition.clone()))
            .collect();
        assert_eq!(
            added,
            vec![
                (
                    "stream.online",
                    "1",
                    json!({"broadcaster_user_id": "chan1"})
                ),
                (
                    "channel.update",
                    "2",
                    json!({"broadcaster_user_id": "chan1"})
                ),
                (
                    "stream.offline",
                    "1",
                    json!({"broadcaster_user_id": "chan1"})
                ),
            ]
        );
        assert!(subs
            .iter()
            .all(|s| s.transport.method == "websocket" && s.transport.session_id == "sess"));
    }

    fn json_response(body: &str) -> &'static str {
        Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    #[tokio::test]
    async fn channel_category_comes_from_get_channel_information() {
        let (url, rx) =
            fake(json_response(r#"{"data":[{"broadcaster_id":"b1","game_id":"33214","game_name":"Fortnite","title":"t"}]}"#)).await;

        let got = within(
            "get_channel_category",
            get_channel_category_from(&url, "b1", "tok", "cid"),
        )
        .await
        .unwrap();

        assert_eq!(got, Some(("33214".to_string(), "Fortnite".to_string())));
        let req = rx.await.unwrap();
        assert!(req.starts_with("GET /helix/x?broadcaster_id=b1 "), "{req}");
        assert!(req.contains("Bearer tok"), "{req}");
    }

    #[tokio::test]
    async fn channel_without_data_has_no_category() {
        let (url, _rx) = fake(json_response(r#"{"data":[]}"#)).await;

        let got = within(
            "get_channel_category",
            get_channel_category_from(&url, "b1", "tok", "cid"),
        )
        .await
        .unwrap();

        assert_eq!(got, None);
    }

    #[tokio::test]
    async fn stream_is_live_only_when_get_streams_returns_a_live_stream() {
        for (body, live) in [
            (r#"{"data":[{"user_id":"b1","type":"live"}]}"#, true),
            (r#"{"data":[]}"#, false),
        ] {
            let (url, rx) = fake(json_response(body)).await;

            let got = within(
                "is_stream_live",
                is_stream_live_from(&url, "b1", "tok", "cid"),
            )
            .await
            .unwrap();

            assert_eq!(got, live, "{body}");
            let req = rx.await.unwrap();
            assert!(req.starts_with("GET /helix/x?user_id=b1 "), "{req}");
        }
    }

    /// 401 だけがトークン更新（1 回）の対象。403 は更新しても直らない。
    #[test]
    fn only_401_write_errors_trigger_a_token_refresh() {
        use crate::chat::Unauthorized;
        assert!(HelixWriteError::AuthRejected(401).is_unauthorized());
        assert!(!HelixWriteError::AuthRejected(403).is_unauthorized());
        assert!(!HelixWriteError::EmptyResponse.is_unauthorized());
    }

    #[test]
    fn read_endpoints_are_the_documented_helix_urls() {
        assert_eq!(
            super::TWITCH_CHANNELS_API_URL,
            "https://api.twitch.tv/helix/channels"
        );
        assert_eq!(
            super::TWITCH_STREAMS_API_URL,
            "https://api.twitch.tv/helix/streams"
        );
    }

    #[test]
    fn subscribes_follow_raid_and_chat_notification_for_the_channel() {
        let subs = desired_subscriptions("chan1", "bot1", "sess", false);

        let got: Vec<_> = subs
            .iter()
            .map(|s| (s.type_, s.version, s.condition.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "channel.follow",
                    "2",
                    json!({"broadcaster_user_id": "chan1", "moderator_user_id": "bot1"})
                ),
                (
                    "channel.raid",
                    "1",
                    json!({"to_broadcaster_user_id": "chan1"})
                ),
                (
                    "channel.chat.notification",
                    "1",
                    json!({"broadcaster_user_id": "chan1", "user_id": "bot1"})
                ),
            ]
        );
        assert!(subs
            .iter()
            .all(|s| s.transport.method == "websocket" && s.transport.session_id == "sess"));
    }

    /// 1 リクエスト分（ヘッダ + ボディ）を読み、固定応答を返して生テキストを送る偽サーバ。
    async fn serve_once(
        listener: TcpListener,
        response: &'static str,
        tx: tokio::sync::oneshot::Sender<String>,
    ) {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut seen: Vec<u8> = Vec::new();
        let mut byte = [0u8; 1];
        while conn.read_exact(&mut byte).await.is_ok() {
            seen.push(byte[0]);
            if seen.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&seen).into_owned();
        let len = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        conn.read_exact(&mut body).await.unwrap();
        conn.write_all(response.as_bytes()).await.unwrap();
        let _ = tx.send(format!("{head}{}", String::from_utf8_lossy(&body)));
    }

    async fn fake(response: &'static str) -> (String, tokio::sync::oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(serve_once(listener, response, tx));
        (format!("http://{addr}/helix/x"), rx)
    }

    const NO_CONTENT: &str = "HTTP/1.1 204 No Content\r\n\r\n";

    #[tokio::test]
    async fn send_chat_message_posts_json_and_returns_message_id() {
        let body = r#"{"data":[{"message_id":"m-1","is_sent":true,"drop_reason":null}]}"#;
        let res: &'static str = Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_boxed_str(),
        );
        let (url, rx) = fake(res).await;

        let id = within(
            "send",
            send_chat_message_to(&url, "b1", "s1", "https://store/x", "tok", "cid"),
        )
        .await
        .unwrap();

        assert_eq!(id, "m-1");
        let req = rx.await.unwrap();
        assert!(req.starts_with("POST /helix/x "), "{req}");
        assert!(req.contains("Bearer tok") && req.contains("cid"), "{req}");
        let sent: serde_json::Value =
            serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(
            sent,
            json!({"broadcaster_id": "b1", "sender_id": "s1", "message": "https://store/x"})
        );
    }

    #[tokio::test]
    async fn send_chat_message_errors_with_drop_reason_when_not_sent() {
        let body = r#"{"data":[{"message_id":"","is_sent":false,"drop_reason":{"code":"msg_duplicate","message":"dup"}}]}"#;
        let res: &'static str = Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_boxed_str(),
        );
        let (url, _rx) = fake(res).await;

        let err = within(
            "send",
            send_chat_message_to(&url, "b1", "s1", "m", "tok", "cid"),
        )
        .await
        .unwrap_err();

        match &err {
            HelixWriteError::Dropped { code, message } => {
                assert_eq!((code.as_str(), message.as_str()), ("msg_duplicate", "dup"));
            }
            other => panic!("Dropped のはず: {other:?}"),
        }
        assert!(err.to_string().contains("msg_duplicate"));
    }

    #[tokio::test]
    async fn pin_uses_put_with_exact_query_and_no_duration() {
        let (url, rx) = fake(NO_CONTENT).await;

        within(
            "pin",
            pins_request(
                reqwest::Method::PUT,
                &url,
                ["b1", "m1", "msg1"],
                "tok",
                "cid",
            ),
        )
        .await
        .unwrap();

        let req = rx.await.unwrap();
        let line = req.lines().next().unwrap();
        assert!(line.starts_with("PUT /helix/x?"), "{line}");
        assert!(line.contains("broadcaster_id=b1"), "{line}");
        assert!(line.contains("moderator_id=m1"), "{line}");
        assert!(line.contains("message_id=msg1"), "{line}");
        assert!(!line.contains("duration_seconds"), "{line}");
        assert!(req.contains("Bearer tok"), "{req}");
    }

    #[tokio::test]
    async fn unpin_uses_delete_with_same_query() {
        let (url, rx) = fake(NO_CONTENT).await;

        within(
            "unpin",
            pins_request(
                reqwest::Method::DELETE,
                &url,
                ["b1", "m1", "msg1"],
                "tok",
                "cid",
            ),
        )
        .await
        .unwrap();

        let line = rx.await.unwrap().lines().next().unwrap().to_string();
        assert!(line.starts_with("DELETE /helix/x?"), "{line}");
        assert!(
            line.contains("broadcaster_id=b1&moderator_id=m1&message_id=msg1"),
            "{line}"
        );
    }

    #[tokio::test]
    async fn unauthorized_and_forbidden_are_reported_as_scope_or_moderator_problems() {
        for (res, code) in [
            (
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
                401,
            ),
            ("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n", 403),
        ] {
            let (url, _rx) = fake(res).await;
            let err = within(
                "pin",
                pins_request(reqwest::Method::PUT, &url, ["b", "m", "x"], "t", "c"),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, HelixWriteError::AuthRejected(c) if c == code),
                "{err:?}"
            );
            assert!(err
                .to_string()
                .contains("スコープ不足、または bot がモデレーターでない"));
        }
    }

    #[tokio::test]
    async fn other_statuses_carry_status_and_body() {
        let (url, _rx) = fake("HTTP/1.1 409 Conflict\r\nContent-Length: 7\r\n\r\npinned!").await;

        let err = within(
            "pin",
            pins_request(reqwest::Method::PUT, &url, ["b", "m", "x"], "t", "c"),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(&err, HelixWriteError::Status { status: 409, body } if body == "pinned!"),
            "{err:?}"
        );
    }

    #[test]
    fn write_endpoints_are_the_documented_helix_urls() {
        assert_eq!(
            super::TWITCH_CHAT_MESSAGES_API_URL,
            "https://api.twitch.tv/helix/chat/messages"
        );
        assert_eq!(
            super::TWITCH_CHAT_PINS_API_URL,
            "https://api.twitch.tv/helix/chat/pins"
        );
    }
}
