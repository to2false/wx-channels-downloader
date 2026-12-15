use super::*;
use channels_core::{Action, ClearFinished};
use std::{
    io::{Read, Write},
    net::TcpListener,
    time::Duration,
};

#[test]
fn channels_prefix_matches_go_v261123() {
    use sha2::{Digest, Sha256};
    let mut prefix = vec![0; 131072];
    transfer::decode(&mut prefix, 123456789);
    assert_eq!(
        format!("{:x}", Sha256::digest(prefix)),
        "1f972db9d304b9c779a59f9830f1b03c98e247a4e1102d926996dd61b60d8e67"
    );
}

#[tokio::test]
async fn video_is_decoded_before_publish_and_remains_after_bulk_clear() {
    let home = tempfile::tempdir().unwrap();
    let dest = home.path().join("Downloads");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let size = stream.read(&mut request).unwrap();
        assert!(
            String::from_utf8_lossy(&request[..size]).starts_with("GET /movie?clip=1&part=test ")
        );
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n")
            .unwrap();
        // MP4 ftyp box masked with the first 16 bytes of the v261123 vector.
        stream
            .write_all(&[
                156, 135, 230, 132, 12, 53, 120, 242, 199, 147, 229, 55, 17, 111, 124, 185,
            ])
            .unwrap();
    });
    let mut queue = Queue::open(home.path(), dest.clone()).unwrap();
    let video = || VideoSource {
        id: "clip".into(),
        title: "../sample".into(),
        url: format!("http://{address}/movie?clip=1&part=test"),
        key: Some(123456789),
    };
    queue.videos(vec![video()]).unwrap();
    assert!(queue.videos(vec![video()]).is_err());
    wait_for(&mut queue, |t| t.status == Status::Finished).await;
    origin.join().unwrap();
    let file = queue.page(Query::default()).tasks.remove(0).file.unwrap();
    assert!(file.starts_with(&dest));
    queue.create("https://example.org/pending").unwrap();
    assert!(queue.clear(ClearFinished::All(2)).is_err());
    assert_eq!(queue.clear(ClearFinished::All(1)).unwrap(), 1);
    assert!(!queue.submitted("clip"));
    assert_eq!(
        queue.page(Query::default()).tasks[0].status,
        Status::Waiting
    );
    assert_eq!(fs::read(file).unwrap(), b"\0\0\0\x10ftypisom\0\0\0\0");
}

#[tokio::test]
async fn standalone_transfer_pause_resume_retry_restart_and_cleanup() {
    let home = tempfile::tempdir().unwrap();
    let dest = home.path().join("Downloads");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("sample.mp4"), b"existing").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let origin = std::thread::spawn(move || {
        for step in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            let len = stream.read(&mut request).unwrap();
            match step {
                0 => stream
                    .write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n")
                    .unwrap(),
                1 => {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nETag: \"one\"\r\n\r\n1234",
                        )
                        .unwrap();
                    wait.recv_timeout(Duration::from_secs(8)).unwrap();
                }
                _ => {
                    let req = String::from_utf8_lossy(&request[..len]).to_lowercase();
                    assert!(req.contains("range: bytes=4-"), "{req}");
                    assert!(req.contains("if-range: \"one\""), "{req}");
                    stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\n\r\n5678").unwrap();
                }
            }
        }
    });
    let mut queue = Queue::open(home.path(), dest.clone()).unwrap();
    queue
        .create(&format!("http://{address}/sample.mp4?key=private"))
        .unwrap();
    let id = queue.page(Query::default()).tasks[0].id;
    queue.apply(id, Action::Start).await.unwrap();
    wait_for(&mut queue, |t| t.status == Status::Failed).await;
    queue.apply(id, Action::Retry).await.unwrap();
    wait_for(&mut queue, |t| t.downloaded == 4).await;
    queue.apply(id, Action::Pause).await.unwrap();
    assert_eq!(queue.page(Query::default()).tasks[0].status, Status::Paused);
    release.send(()).unwrap();
    queue.apply(id, Action::Resume).await.unwrap();
    wait_for(&mut queue, |t| t.status == Status::Finished).await;
    origin.join().unwrap();
    drop(queue);
    let mut queue = Queue::open(home.path(), dest.clone()).unwrap();
    let task = queue.page(Query::default()).tasks.remove(0);
    assert_eq!(task.status, Status::Finished);
    assert!(
        !fs::read_to_string(home.path().join("downloads.json"))
            .unwrap()
            .contains("private")
    );
    queue.clear(ClearFinished::One(id)).unwrap();
    assert_eq!(queue.page(Query::default()).total, 0);
    assert_eq!(fs::read(task.file.unwrap()).unwrap(), b"12345678");
    assert_eq!(fs::read(dest.join("sample.mp4")).unwrap(), b"existing");
}

#[tokio::test]
async fn redirect_streams_chunked_body_without_leaking_source_url() {
    let home = tempfile::tempdir().unwrap();
    let dest = home.path().join("Downloads");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = std::thread::spawn(move || {
        let mut request = [0; 4096];
        let (mut stream, _) = listener.accept().unwrap();
        assert!(stream.read(&mut request).unwrap() > 0);
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        drop(stream);
        let (mut stream, _) = listener.accept().unwrap();
        let n = stream.read(&mut request).unwrap();
        let req = String::from_utf8_lossy(&request[..n]);
        assert!(req.starts_with("GET /final "));
        assert!(!req.contains("private"));
        stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n").unwrap();
    });
    let mut queue = Queue::open(home.path(), dest.clone()).unwrap();
    queue
        .create(&format!("http://{address}/video?token=private"))
        .unwrap();
    queue.apply(1, Action::Start).await.unwrap();
    wait_for(&mut queue, |t| t.status == Status::Finished).await;
    origin.join().unwrap();
    assert_eq!(fs::read(dest.join("video")).unwrap(), b"abcdef");
}

#[tokio::test]
async fn rejects_changed_resume_target_and_discards_incomplete_file() {
    let home = tempfile::tempdir().unwrap();
    let dest = home.path().join("Downloads");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let origin = std::thread::spawn(move || {
        let mut request = [0; 4096];
        let (mut stream, _) = listener.accept().unwrap();
        assert!(stream.read(&mut request).unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nETag: \"old\"\r\n\r\n1234")
            .unwrap();
        wait.recv_timeout(Duration::from_secs(8)).unwrap();
        drop(stream);
        let (mut stream, _) = listener.accept().unwrap();
        assert!(stream.read(&mut request).unwrap() > 0);
        stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\nETag: \"new\"\r\n\r\n5678").unwrap();
    });
    let mut queue = Queue::open(home.path(), dest.clone()).unwrap();
    queue
        .create(&format!("http://{address}/video?token=private"))
        .unwrap();
    queue.apply(1, Action::Start).await.unwrap();
    wait_for(&mut queue, |t| t.downloaded == 4).await;
    queue.apply(1, Action::Pause).await.unwrap();
    release.send(()).unwrap();
    queue.apply(1, Action::Resume).await.unwrap();
    wait_for(&mut queue, |t| t.status == Status::Failed).await;
    origin.join().unwrap();
    assert!(
        !queue.page(Query::default()).tasks[0]
            .error
            .contains("private")
    );
    assert_eq!(fs::read_dir(dest).unwrap().count(), 0);
}

#[tokio::test]
async fn shutdown_cancels_stalled_response_and_reopens_as_paused() {
    let home = tempfile::tempdir().unwrap();
    let dest = home.path().join("Downloads");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        assert!(stream.read(&mut request).unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\n1234")
            .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        assert_eq!(stream.read(&mut request).unwrap(), 0);
    });
    let mut queue = Queue::open(home.path(), dest.clone()).unwrap();
    queue.create(&format!("http://{address}/video")).unwrap();
    queue.apply(1, Action::Start).await.unwrap();
    wait_for(&mut queue, |t| t.downloaded == 4).await;
    tokio::time::timeout(Duration::from_secs(2), queue.shutdown())
        .await
        .unwrap()
        .unwrap();
    drop(queue);
    origin.join().unwrap();
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    let queue = Queue::open(home.path(), dest).unwrap();
    let task = queue.page(Query::default()).tasks.remove(0);
    assert_eq!(task.status, Status::Paused);
    assert_eq!(task.downloaded, 0);
}

async fn wait_for(queue: &mut Queue, ready: impl Fn(&Task) -> bool) {
    for _ in 0..150 {
        queue.tick().unwrap();
        if ready(&queue.page(Query::default()).tasks[0]) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("unexpected state {:?}", queue.page(Query::default()));
}

#[tokio::test]
async fn successful_http_error_page_is_not_published_as_video() {
    let home = tempfile::tempdir().unwrap();
    let dest = home.path().join("Downloads");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n<html></html>")
            .unwrap();
    });
    let mut queue = Queue::open(home.path(), dest.clone()).unwrap();
    queue
        .videos(vec![VideoSource {
            id: "42".into(),
            title: "sample".into(),
            url: format!("http://{address}/expired"),
            key: None,
        }])
        .unwrap();
    wait_for(&mut queue, |task| task.status == Status::Failed).await;
    origin.join().unwrap();
    assert_eq!(fs::read_dir(dest).unwrap().count(), 0);
}
