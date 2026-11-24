use crate::api::{get_tokens_by_code, get_tokens_by_refresh, TWITCH_OAUTH2_AUTHZ_URL};
use crate::store::DBStore;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect},
    routing::get,
    Router,
};
use jfs::Store;
use log::{info, warn};
use serde::Deserialize;
use std::borrow::Cow;
use std::net::ToSocketAddrs;
use std::path::Path;
use std::sync::Arc;
use std::{net::SocketAddr, path::PathBuf};
use tokio::sync::Notify;

/// `auth-code` が要求するスコープ（空白区切り）。
const SCOPES: &str = "chat:read chat:edit moderator:manage:banned_users channel:moderate moderator:read:chatters moderator:read:followers user:read:follows user:read:chat user:write:chat moderator:manage:chat_messages";

pub async fn auth_code_grant(
    listen_addr: &str,
    db_dir: &Path,
    db_name: &str,
    client_id: &str,
    client_secret: &str,
) -> anyhow::Result<()> {
    let addr = listen_addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| anyhow::anyhow!("listen_address を解決できません: {listen_addr}"))?;
    // ブラウザ起動より前に bind する（起動直後のアクセスが接続拒否にならないように）
    let listener = bind_listener(addr)?;
    let done = Arc::new(Notify::new());
    let state = ServerState {
        db_dir: db_dir.to_path_buf(),
        db_name: db_name.to_string(),
        client_id: client_id.to_string(),
        client_secret: client_secret.to_string(),
        listen_addr: listen_addr.to_string(),
        done: done.clone(),
    };
    let url = format!("http://{}", listen_addr);
    if let Err(err) = webbrowser::open(&url) {
        warn!("ブラウザを開けませんでした ({err})。手動で {url} を開いてください");
    }
    serve(listener, state, async move { done.notified().await }).await?;
    Ok(())
}

pub async fn refresh_token_grant(
    db_dir: &Path,
    db_name: &str,
    client_id: &str,
    client_secret: &str,
) -> anyhow::Result<()> {
    let db = Store::new(db_dir)?;
    let obj = db.get::<DBStore>(db_name)?;
    let (access_token, refresh_token) =
        get_tokens_by_refresh(&obj.refresh_token, client_id, client_secret).await?;
    let updated_obj = DBStore {
        access_token,
        refresh_token,
        ..obj
    };
    db.save_with_id(&updated_obj, db_name)?;
    Ok(())
}

#[derive(Clone)]
struct ServerState {
    db_dir: PathBuf,
    db_name: String,
    client_id: String,
    client_secret: String,
    listen_addr: String,
    /// トークン保存に成功したら通知し、サーバを終了させる
    done: Arc<Notify>,
}

/// 子プロセスへ継承されない待受ソケットを作る。
///
/// `tokio::net::TcpListener::bind`（mio）は Windows で継承可能なソケットを作るため、
/// `webbrowser` が起動したブラウザ（未起動時は新規プロセスとして常駐する）にハンドルが
/// 引き継がれ、tcyb 終了後もポートが塞がり続ける。std の bind は
/// `WSA_FLAG_NO_HANDLE_INHERIT` 付きで作るので、std で bind してから tokio に渡す。
fn bind_listener(addr: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    let listener = std::net::TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(listener)
}

async fn serve(
    listener: tokio::net::TcpListener,
    state: ServerState,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let app = Router::new()
        .route("/", get(auth))
        .route("/callback", get(callback))
        .with_state(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

async fn auth(State(state): State<ServerState>) -> impl IntoResponse {
    let state_id = &uuid::Uuid::new_v4().to_string();
    let redirect_uri = &format!("http://{}/callback", state.listen_addr);
    let params: Vec<(&str, &str)> = vec![
        ("client_id", &state.client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", SCOPES),
        ("force_verify", "true"),
        ("state", state_id),
    ];
    let queries = params
        .iter()
        .map(|p| format!("{}={}", p.0, p.1))
        .collect::<Vec<_>>()
        .join("&");

    Redirect::to(format!("{}?{}", TWITCH_OAUTH2_AUTHZ_URL, queries).as_str()).into_response()
}

#[derive(Debug, Deserialize, Default)]
struct Callback {
    code: String,
}

async fn callback(code: Query<Callback>, State(state): State<ServerState>) -> impl IntoResponse {
    match obtain_access_token(
        &format!("http://{}/callback", state.listen_addr),
        &code.code,
        &state.client_id,
        &state.client_secret,
        &state.db_name,
        state.db_dir,
    )
    .await
    {
        Ok(_) => {
            let msg = "tokens updated successfully";
            info!("{}", msg);
            state.done.notify_one();
            (StatusCode::OK, Cow::from(msg))
        }
        Err(err) => {
            let msg = format!("failed to update tokens: {}", err);
            warn!("{}", msg);
            (StatusCode::INTERNAL_SERVER_ERROR, Cow::from(msg))
        }
    }
}

async fn obtain_access_token(
    redirect_uri: &str,
    code: &str,
    client_id: &str,
    client_secret: &str,
    db_name: &str,
    db_dir: PathBuf,
) -> anyhow::Result<()> {
    let (access_token, refresh_token) =
        get_tokens_by_code(redirect_uri, code, client_id, client_secret).await?;
    crate::store::save_tokens(&db_dir, db_name, access_token, refresh_token)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SCOPES;

    /// 待受ソケットが子プロセスへ継承されると、子（auth-code では新規起動したブラウザ）が
    /// 生きている間ポートが解放されない。listener を閉じた直後に同じポートへ再 bind できること。
    #[tokio::test]
    async fn serve_returns_and_releases_port_on_shutdown() {
        let listener = super::bind_listener("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        let state = super::ServerState {
            db_dir: Default::default(),
            db_name: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            listen_addr: addr.to_string(),
            done: Default::default(),
        };
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(super::serve(listener, state, async move {
            let _ = rx.await;
        }));
        tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("serve did not stop after shutdown signal")
            .unwrap()
            .unwrap();
        assert!(std::net::TcpListener::bind(addr).is_ok());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn listener_is_not_inherited_by_child_processes() {
        let listener = super::bind_listener("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping", "-n", "6", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        drop(listener);
        let rebind = std::net::TcpListener::bind(addr);
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            rebind.is_ok(),
            "child process kept the port open: {rebind:?}"
        );
    }

    #[test]
    fn scopes_include_chat_read_for_chat_notification_and_keep_existing() {
        let scopes: Vec<&str> = SCOPES.split(' ').collect();
        assert!(scopes.contains(&"user:read:chat"));
        assert!(scopes.contains(&"user:write:chat"));
        assert!(scopes.contains(&"moderator:manage:chat_messages"));
        for kept in [
            "chat:read",
            "chat:edit",
            "moderator:manage:banned_users",
            "channel:moderate",
            "moderator:read:chatters",
            "moderator:read:followers",
            "user:read:follows",
        ] {
            assert!(scopes.contains(&kept), "{kept} が落ちている");
        }
    }
}
