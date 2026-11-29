use super::*;

fn site() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<!doctype html>").unwrap();
    std::fs::write(dir.path().join("adroit-web_bg.wasm"), b"\0asm").unwrap();
    std::fs::create_dir(dir.path().join("snippets")).unwrap();
    std::fs::write(dir.path().join("snippets").join("a.js"), "export {}").unwrap();
    dir
}

async fn asked(root: Option<&Path>, request: &str) -> String {
    let (mut near, mut far) = tokio::io::duplex(1 << 16);
    answer(request.as_bytes(), root, &mut near).await.unwrap();
    drop(near);
    let mut out = String::new();
    far.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn the_root_is_answered_with_index_html() {
    let site = site();
    let out = asked(Some(site.path()), "GET / HTTP/1.1\r\nHost: x\r\n\r\n").await;
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
    assert!(out.contains("Content-Type: text/html; charset=utf-8\r\n"));
    assert!(out.ends_with("<!doctype html>"));
}

#[tokio::test]
async fn webassembly_and_snippets_go_with_the_types_browsers_run_them_by() {
    let site = site();
    let wasm = asked(
        Some(site.path()),
        "GET /adroit-web_bg.wasm?v=1 HTTP/1.1\r\n\r\n",
    )
    .await;
    assert!(
        wasm.contains("Content-Type: application/wasm\r\n"),
        "{wasm}"
    );
    let js = asked(Some(site.path()), "GET /snippets/a.js HTTP/1.1\r\n\r\n").await;
    assert!(
        js.contains("Content-Type: text/javascript; charset=utf-8\r\n"),
        "{js}"
    );
}

#[tokio::test]
async fn head_is_answered_without_the_body() {
    let site = site();
    let out = asked(Some(site.path()), "HEAD / HTTP/1.1\r\n\r\n").await;
    assert!(out.contains("Content-Length: 15\r\n"), "{out}");
    assert!(out.ends_with("\r\n\r\n"));
}

#[tokio::test]
async fn nothing_outside_the_root_is_answered() {
    let site = site();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), "no").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path().join("secret"), site.path().join("link")).unwrap();
    for target in [
        "/../secret",
        "/snippets/../../secret",
        "//etc/passwd",
        "/link",
        "/missing",
    ] {
        let out = asked(Some(site.path()), &format!("GET {target} HTTP/1.1\r\n\r\n")).await;
        assert!(
            out.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{target}: {out}"
        );
    }
}

#[tokio::test]
async fn only_reading_is_answered() {
    let site = site();
    let out = asked(Some(site.path()), "POST / HTTP/1.1\r\n\r\n").await;
    assert!(
        out.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
        "{out}"
    );
}

#[tokio::test]
async fn a_server_without_the_client_says_so() {
    let out = asked(None, "GET / HTTP/1.1\r\n\r\n").await;
    assert!(out.starts_with("HTTP/1.1 404 Not Found\r\n"));
    assert!(out.ends_with("this server has no Adroit Web installed\n"));
}

#[test]
fn a_request_becomes_a_websocket_only_when_it_asks_to() {
    assert!(is_upgrade(
        b"GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
    ));
    assert!(is_upgrade(
        b"GET / HTTP/1.1\r\nupgrade: h2c, WebSocket\r\n\r\n"
    ));
    assert!(!is_upgrade(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"));
    assert!(!is_upgrade(b"GET /?Upgrade:websocket HTTP/1.1\r\n\r\n"));
}

#[tokio::test]
async fn a_head_is_read_to_its_blank_line_and_given_back_whole() {
    let (mut near, mut far) = tokio::io::duplex(1024);
    near.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\nafter")
        .await
        .unwrap();
    drop(near);
    let head = read_head(&mut far).await.unwrap();
    assert_eq!(head, b"GET / HTTP/1.1\r\nHost: x\r\n\r\n");
    let mut again = Prefixed::new(head, far);
    let mut all = Vec::new();
    again.read_to_end(&mut all).await.unwrap();
    assert_eq!(all, b"GET / HTTP/1.1\r\nHost: x\r\n\r\nafter");
}

#[tokio::test]
async fn a_head_too_long_is_refused() {
    let (mut near, mut far) = tokio::io::duplex(MAX_HEAD * 2);
    near.write_all(&vec![b'a'; MAX_HEAD + 10]).await.unwrap();
    assert!(read_head(&mut far).await.is_err());
}

#[test]
fn the_client_is_found_where_a_tarball_or_a_prefix_puts_it() {
    let unpacked = tempfile::tempdir().unwrap();
    std::fs::create_dir(unpacked.path().join("web")).unwrap();
    assert_eq!(
        beside(&unpacked.path().join("adroit-server")),
        Some(unpacked.path().join("web"))
    );
    let prefix = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(prefix.path().join("bin")).unwrap();
    std::fs::create_dir_all(prefix.path().join("share/adroit-server/web")).unwrap();
    assert_eq!(
        beside(&prefix.path().join("bin/adroit-server")),
        Some(prefix.path().join("share/adroit-server/web"))
    );
    let bare = tempfile::tempdir().unwrap();
    std::fs::create_dir(bare.path().join("bin")).unwrap();
    assert_eq!(beside(&bare.path().join("bin/adroit-server")), None);
}
