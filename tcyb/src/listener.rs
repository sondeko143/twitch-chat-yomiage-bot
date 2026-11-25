//! 子プロセスへ継承されない TCP 待受ソケット。

use std::net::SocketAddr;
use tokio::net::TcpListener;

/// 子プロセスへ継承されない待受ソケットを作る。
///
/// `tokio::net::TcpListener::bind`（mio）は Windows で継承可能なソケットを作る。
/// `std::process::Command` は常にハンドル継承付きで子を起動するので、子（`auth-code` が開く
/// ブラウザや `read-chat` の translate_command）が生きている間、listener を閉じても・tcyb が
/// 終了してもポートが塞がり続ける。std の bind は `WSA_FLAG_NO_HANDLE_INHERIT` 付きで作るので、
/// std で bind してから tokio に渡す。
pub fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let listener = std::net::TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener)
}
