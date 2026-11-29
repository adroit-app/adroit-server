use super::*;
use adroit_link::{Connection, Identity, Role, Want, byte_stream, initiate, respond};

/// A client's end of a `file` stream the server answers.
async fn file_stream() -> (Connection, Stream) {
    let client = Identity::generate();
    let server = Identity::generate();
    let (a, b) = tokio::io::duplex(1 << 20);
    let (ar, aw) = byte_stream(a);
    let (br, bw) = byte_stream(b);
    let (secure_client, served) = tokio::join!(
        initiate(ar, aw, &client, Some(server.fingerprint()), Want::Link),
        respond(br, bw, &server),
    );
    let client = Connection::new(secure_client.unwrap(), Role::Client);
    let mut server = Connection::new(served.unwrap().0, Role::Server);
    let stream = client.open("file").unwrap();
    tokio::spawn(async move {
        while let Some(stream) = server.accept().await {
            tokio::spawn(serve(stream));
        }
    });
    (client, stream)
}

async fn ask(stream: &mut Stream, request: FileRequest) -> FileReply {
    stream
        .send(serde_json::to_vec(&request).unwrap())
        .await
        .unwrap();
    next(stream).await
}

async fn next(stream: &mut Stream) -> FileReply {
    let message = tokio::time::timeout(Duration::from_secs(10), stream.recv())
        .await
        .expect("in time")
        .unwrap()
        .unwrap();
    serde_json::from_slice(&message).unwrap()
}

fn path(dir: &tempfile::TempDir, name: &str) -> String {
    dir.path().join(name).to_string_lossy().into_owned()
}

#[tokio::test]
async fn a_file_reads_back_as_it_was_written_with_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let (_link, mut stream) = file_stream().await;
    let file = path(&dir, "a.txt");
    let written = ask(
        &mut stream,
        FileRequest::Write {
            id: "w".into(),
            path: file.clone(),
            contents: B64.encode("hello\n"),
            expected: None,
        },
    )
    .await;
    let FileReply::Written { version, .. } = written else {
        panic!("{written:?}");
    };
    let read = ask(
        &mut stream,
        FileRequest::Read {
            id: "r".into(),
            path: file,
        },
    )
    .await;
    assert_eq!(
        read,
        FileReply::Read {
            id: "r".into(),
            contents: B64.encode("hello\n"),
            version,
        }
    );
}

#[tokio::test]
async fn a_write_from_a_version_an_agent_changed_since_is_a_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let (_link, mut stream) = file_stream().await;
    let file = path(&dir, "b.txt");
    std::fs::write(&file, "first").unwrap();
    let FileReply::Read { version, .. } = ask(
        &mut stream,
        FileRequest::Read {
            id: "r".into(),
            path: file.clone(),
        },
    )
    .await
    else {
        panic!();
    };
    std::fs::write(&file, "the agent's").unwrap();
    let refused = ask(
        &mut stream,
        FileRequest::Write {
            id: "w".into(),
            path: file.clone(),
            contents: B64.encode("mine"),
            expected: Some(version),
        },
    )
    .await;
    assert!(matches!(
        refused,
        FileReply::Conflict {
            current: Some(_),
            ..
        }
    ));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "the agent's");
    let creating_over = ask(
        &mut stream,
        FileRequest::Write {
            id: "c".into(),
            path: file,
            contents: B64.encode("new"),
            expected: None,
        },
    )
    .await;
    assert!(matches!(creating_over, FileReply::Conflict { .. }));
}

#[tokio::test]
async fn a_relative_path_is_refused_and_a_missing_file_stats_as_none() {
    let dir = tempfile::tempdir().unwrap();
    let (_link, mut stream) = file_stream().await;
    let relative = ask(
        &mut stream,
        FileRequest::Stat {
            id: "s".into(),
            path: "a.txt".into(),
        },
    )
    .await;
    assert!(matches!(relative, FileReply::Failed { .. }));
    let missing = ask(
        &mut stream,
        FileRequest::Stat {
            id: "m".into(),
            path: path(&dir, "none"),
        },
    )
    .await;
    assert_eq!(
        missing,
        FileReply::Stat {
            id: "m".into(),
            stat: None
        }
    );
}

#[tokio::test]
async fn a_watched_file_changed_by_another_is_told_and_one_s_own_write_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let (_link, mut stream) = file_stream().await;
    let file = path(&dir, "w.txt");
    std::fs::write(&file, "v1").unwrap();
    let watching = ask(
        &mut stream,
        FileRequest::Watch {
            id: "w".into(),
            paths: vec![file.clone()],
        },
    )
    .await;
    assert_eq!(watching, FileReply::Done { id: "w".into() });
    let FileReply::Read { version, .. } = ask(
        &mut stream,
        FileRequest::Read {
            id: "r".into(),
            path: file.clone(),
        },
    )
    .await
    else {
        panic!();
    };
    let own = ask(
        &mut stream,
        FileRequest::Write {
            id: "o".into(),
            path: file.clone(),
            contents: B64.encode("v2"),
            expected: Some(version),
        },
    )
    .await;
    assert!(matches!(own, FileReply::Written { .. }));
    std::fs::write(&file, "v3").unwrap();
    let told = next(&mut stream).await;
    assert!(
        matches!(told, FileReply::Changed { path, version: Some(v) } if path == file && v == FileVersion::of("v3", v.modified))
    );
}

#[tokio::test]
async fn search_finds_matching_lines_up_to_its_limit() {
    if std::process::Command::new("rg")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("rg is not installed; skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (_link, mut stream) = file_stream().await;
    std::fs::write(dir.path().join("a:b.rs"), "fn main() {}\nfn other() {}\n").unwrap();
    let found = ask(
        &mut stream,
        FileRequest::Search {
            id: "s".into(),
            root: dir.path().to_string_lossy().into_owned(),
            pattern: "fn ".into(),
            glob: None,
            limit: 1,
        },
    )
    .await;
    let FileReply::Matches {
        matches, truncated, ..
    } = found
    else {
        panic!("{found:?}");
    };
    assert!(truncated);
    assert_eq!(matches.len(), 1);
    assert!(matches[0].path.ends_with("a:b.rs"), "{}", matches[0].path);
    assert_eq!(matches[0].line, 1);
    assert_eq!(matches[0].text, "fn main() {}");
}
