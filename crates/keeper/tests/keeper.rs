#![cfg(unix)]

use std::time::Duration;

use adroit_keeper::{Answer, Attached, Client, Keeper, Output, Request, Signal};

fn serving(dir: &std::path::Path, held: usize) -> Client {
    let socket = dir.join("keeper.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let keeper = Keeper::holding(Some(dir.join("logs")), held);
    tokio::spawn(async move { keeper.serve(listener).await });
    Client::new(socket)
}

async fn spawn(client: &Client, id: &str, script: &str, dir: &std::path::Path) {
    let answer = client
        .ask(&Request::Spawn {
            id: id.into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: Vec::new(),
            dir: dir.to_path_buf(),
        })
        .await
        .unwrap();
    assert_eq!(answer, Answer::Done);
}

/// What `attached` is sent until `want` bytes arrived or the child ended.
async fn read(attached: &mut Attached, want: usize) -> (Vec<u8>, Vec<Output>) {
    let mut bytes = Vec::new();
    let mut others = Vec::new();
    while bytes.len() < want {
        let next = tokio::time::timeout(Duration::from_secs(10), attached.next())
            .await
            .expect("in time")
            .unwrap();
        match next {
            Some(Output::Data { data, .. }) => bytes.extend(Attached::bytes(&data).unwrap()),
            Some(other) => {
                let ended = matches!(other, Output::Exited { .. } | Output::Unknown);
                others.push(other);
                if ended {
                    break;
                }
            }
            None => break,
        }
    }
    (bytes, others)
}

#[tokio::test]
async fn a_child_s_output_is_read_as_it_comes_and_its_input_reaches_it() {
    let dir = tempfile::tempdir().unwrap();
    let client = serving(dir.path(), 1 << 20);
    spawn(
        &client,
        "echo",
        "printf hello; read line; printf \" $line\"",
        dir.path(),
    )
    .await;
    let mut attached = client.attach("echo", 0).await.unwrap();
    assert_eq!(read(&mut attached, 5).await.0, b"hello");
    client.write("echo", b"world\n").await.unwrap();
    let (bytes, rest) = read(&mut attached, usize::MAX).await;
    assert_eq!(bytes, b" world");
    assert!(matches!(rest.last(), Some(Output::Exited { exit }) if exit.code == Some(0)));
}

#[tokio::test]
async fn a_client_that_comes_back_attaches_from_where_it_left_off() {
    let dir = tempfile::tempdir().unwrap();
    let client = serving(dir.path(), 1 << 20);
    spawn(
        &client,
        "two",
        "printf first; read line; printf second",
        dir.path(),
    )
    .await;
    let mut attached = client.attach("two", 0).await.unwrap();
    assert_eq!(read(&mut attached, 5).await.0, b"first");
    drop(attached);
    client.write("two", b"\n").await.unwrap();
    let mut again = client.attach("two", 5).await.unwrap();
    assert_eq!(read(&mut again, usize::MAX).await.0, b"second");
}

#[tokio::test]
async fn output_beyond_what_is_held_is_reported_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let client = serving(dir.path(), 4);
    spawn(&client, "long", "printf abcdefgh", dir.path()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut attached = client.attach("long", 0).await.unwrap();
    let (bytes, others) = read(&mut attached, usize::MAX).await;
    assert_eq!(others.first(), Some(&Output::Dropped { first: 4 }));
    assert_eq!(bytes, b"efgh");
}

#[tokio::test]
async fn a_child_is_listed_signalled_and_forgotten_once_it_ended() {
    let dir = tempfile::tempdir().unwrap();
    let client = serving(dir.path(), 1 << 20);
    spawn(&client, "sleeper", "exec sleep 30", dir.path()).await;
    let Answer::Children { children } = client.ask(&Request::List).await.unwrap() else {
        panic!("not a list");
    };
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, "sleeper");
    assert!(children[0].exited.is_none());
    assert!(matches!(
        client
            .ask(&Request::Forget {
                id: "sleeper".into()
            })
            .await
            .unwrap(),
        Answer::Failed { .. }
    ));
    client
        .done(&Request::Signal {
            id: "sleeper".into(),
            signal: Signal::Kill,
        })
        .await
        .unwrap();
    let mut attached = client.attach("sleeper", 0).await.unwrap();
    let (_, others) = read(&mut attached, usize::MAX).await;
    assert!(matches!(others.last(), Some(Output::Exited { exit }) if exit.code.is_none()));
    client
        .done(&Request::Forget {
            id: "sleeper".into(),
        })
        .await
        .unwrap();
    let mut gone = client.attach("sleeper", 0).await.unwrap();
    assert_eq!(read(&mut gone, usize::MAX).await.1, [Output::Unknown]);
}

#[tokio::test]
async fn an_id_is_held_by_one_child_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let client = serving(dir.path(), 1 << 20);
    spawn(&client, "one", "exec sleep 30", dir.path()).await;
    let again = client
        .ask(&Request::Spawn {
            id: "one".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "true".into()],
            env: Vec::new(),
            dir: dir.path().to_path_buf(),
        })
        .await
        .unwrap();
    assert!(matches!(again, Answer::Failed { .. }));
    client
        .done(&Request::Signal {
            id: "one".into(),
            signal: Signal::Kill,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn output_longer_than_one_line_of_the_protocol_holds_is_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let client = serving(dir.path(), 8 << 20);
    spawn(
        &client,
        "long",
        "head -c 3000000 /dev/zero; exec sleep 30",
        dir.path(),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut attached = client.attach("long", 0).await.unwrap();
    assert_eq!(read(&mut attached, 3_000_000).await.0.len(), 3_000_000);
    client
        .done(&Request::Signal {
            id: "long".into(),
            signal: Signal::Kill,
        })
        .await
        .unwrap();
}
