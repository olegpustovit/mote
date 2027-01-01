use super::*;
use mote::{http::{Body, Ctx, Reply, Req}, test, upload::{self, Take}};
use std::{cell::{Cell, RefCell}, sync::{Mutex, atomic::{AtomicU32, Ordering::Relaxed}}};

fn bucket(host: String) -> Bucket {
    Bucket { host, region: "us-east-1".into(), name: "examplebucket".into(), key_id: "AKIAIOSFODNN7EXAMPLE".into(), secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        path_style: true, tls: false, limits: Limits { attempts: 3, attempt: Duration::from_millis(300), total: Duration::from_secs(1) } }
}

/// The examples of the Signature Version 4 page in the S3 documentation.
#[test]
fn signatures_match_the_documentation() {
    let mut b = bucket("s3.amazonaws.com".into());
    b.path_style = false;
    for (call, signature) in [
        (Call { query: &[("lifecycle", "")], ..Call::default() }, "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"),
        (Call { query: &[("max-keys", "2"), ("prefix", "J")], ..Call::default() }, "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"),
        (Call { key: "test.txt", headers: &[("range", "bytes=0-9")], ..Call::default() }, "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"),
    ] {
        let head = String::from_utf8(b.head(&call, "20130524T000000Z")).unwrap();
        assert!(head.contains(&format!("Signature={signature}\r\n")), "{head}");
        assert!(head.contains("\r\nhost: examplebucket.s3.amazonaws.com\r\n"));
    }
}

#[test]
fn keys_are_escaped_and_times_and_base64_have_their_form() {
    let b = bucket("127.0.0.1:1".into());
    let head = String::from_utf8(b.head(&Call { key: "a b/ü+~", query: &[("uploadId", "x/y=")], ..Call::default() }, "20130524T000000Z")).unwrap();
    assert!(head.starts_with("GET /examplebucket/a%20b/%C3%BC%2B~?uploadId=x%2Fy%3D HTTP/1.1\r\n"), "{head}");
    let s = stamp();
    assert!(s.len() == 16 && s.as_bytes()[8] == b'T' && s.ends_with('Z') && s.starts_with("20"), "{s}");
    for (plain, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg==")] { assert_eq!(base64(plain.as_bytes()), text) }
}

type Seen = Vec<(String, String, String, usize)>;
/// Runs `f` against a server whose answers come from `reply(number of the call, method, path and query)`.
fn against(reply: fn(u32, &str, &str) -> (u16, String), f: impl AsyncFnOnce(&Bucket, &dyn Fn() -> Seen) + Send + 'static) {
    std::thread::spawn(move || {
        let seen: &'static Mutex<Seen> = Box::leak(Box::default());
        let count: &'static AtomicU32 = Box::leak(Box::default());
        let handler: &'static _ = Box::leak(Box::new(async move |r: &Req<'_>, c: &mut Ctx| {
            let target = if r.query.is_empty() { r.path.to_owned() } else { format!("{}?{}", r.path, r.query) };
            let (method, auth) = (r.method.to_owned(), r.header("x-amz-content-sha256").unwrap_or_default().to_owned());
            let (status, text) = reply(count.fetch_add(1, Relaxed), &method, &target);
            let mut body = Vec::new();
            // A refusal comes before the body was read.
            if status < 400 { while let Some(b) = c.upload.next().await.unwrap() { body.extend_from_slice(b) } assert_eq!(hex(&digest(&body)), auth); }
            seen.lock().unwrap().push((method, target, String::from_utf8_lossy(&body[..body.len().min(4000)]).into_owned(), body.len()));
            c.header("etag", "\"tag&1\"");
            c.header("x-amz-version-id", "v1");
            c.out.extend_from_slice(text.as_bytes());
            Reply { status, ctype: "application/xml", extra: "", body: Body::Out }
        }));
        let listener = std::net::TcpListener::bind(test::address()).unwrap();
        let b = bucket(listener.local_addr().unwrap().to_string());
        let (done, failed) = (std::rc::Rc::new(Cell::new(false)), std::rc::Rc::new(RefCell::new(None)));
        let (mark, slot) = (done.clone(), failed.clone());
        rt::run(async move {
            rt::spawn(async move { let r = upload::serve_on(listener, upload::Limits::default(), |_| Take::Stream(64 << 20), handler).await; if let Err(e) = r { *slot.borrow_mut() = Some(e) } });
            f(&b, &|| seen.lock().unwrap().clone()).await;
            mark.set(true);
            rt::stop();
        }).unwrap();
        assert!(done.get() && failed.borrow().is_none());
    }).join().unwrap();
}

#[test]
fn an_upload_in_parts_from_begin_to_complete() {
    against(|_, _, target| (200, if target.ends_with("?uploads=") { "<InitiateMultipartUploadResult xmlns=\"x\"><Key>k</Key><UploadId>id+/=</UploadId></InitiateMultipartUploadResult>".into() }
        else if target.ends_with("?uploadId=id%2B%2F%3D") { " \n<?xml version=\"1.0\"?>\n<CompleteMultipartUploadResult><ETag>x</ETag></CompleteMultipartUploadResult>".into() } else { String::new() }), async |b, seen| {
        let id = b.begin("k").await.unwrap();
        assert_eq!(id, "id+/=");
        let part = vec![7; 9 << 20];
        let tag = b.part("k", &id, 1, &part, digest(&part)).await.unwrap();
        assert_eq!(tag, "\"tag&1\"");
        b.complete("k", &id, &[(1, tag)]).await.unwrap();
        assert_eq!(b.put("k", b"x", digest(b"x")).await.unwrap(), "v1");
        let seen = seen();
        assert_eq!((seen[1].1.as_str(), seen[1].3), ("/examplebucket/k?partNumber=1&uploadId=id%2B%2F%3D", part.len()));
        assert!(seen[2].2.ends_with("<Part><PartNumber>1</PartNumber><ETag>\"tag&amp;1\"</ETag></Part></CompleteMultipartUpload>"), "{}", seen[2].2);
    });
}

#[test]
fn a_completion_that_fails_inside_a_200_is_an_error() {
    against(|_, _, _| (200, "<?xml version=\"1.0\"?>\n<Error><Code>InvalidPart</Code></Error>".into()), async |b, seen| {
        let e = b.complete("k", "id", &[(1, "t".into())]).await.unwrap_err();
        assert_eq!((e.status(), e.code()), (200, "InvalidPart"));
        assert_eq!(seen().len(), 1);
    });
}

#[test]
fn passing_faults_are_tried_again_and_refusals_are_not() {
    against(|n, _, target| match (target, n) {
        ("/examplebucket/busy", 0) => (503, "<Error><Code>SlowDown</Code></Error>".into()),
        ("/examplebucket/busy", 1) => (500, String::new()),
        ("/examplebucket/busy", _) => (200, "ok".into()),
        ("/examplebucket/down", _) => (503, String::new()),
        _ => (403, "<Error><Code>AccessDenied</Code><Message>no</Message></Error>".into()),
    }, async |b, seen| {
        assert_eq!(b.get("busy", 10).await.unwrap(), b"ok");
        assert_eq!(seen().len(), 3);
        // Refused while the body is still on its way.
        let large = vec![1; 8 << 20];
        let e = b.put("secret", &large, digest(&large)).await.unwrap_err();
        assert_eq!((e.status(), e.code()), (403, "AccessDenied"));
        assert_eq!(seen().len(), 4);
        assert_eq!(b.get("down", 10).await.unwrap_err().status(), 503);
        assert_eq!(seen().len(), 7);
    });
}

#[test]
fn listing_removal_and_unfinished_uploads_over_pages() {
    against(|_, _, target| (200, match target {
        "/examplebucket/?list-type=2&max-keys=2&prefix=p%2F" => "<ListBucketResult><Name>b</Name><IsTruncated>true</IsTruncated><Contents><Key>p/a&amp;b</Key><Size>5</Size></Contents><Contents><Key>p/c</Key><Size>6</Size></Contents></ListBucketResult>",
        "/examplebucket/?list-type=2&max-keys=2&prefix=p%2F&start-after=p%2Fc" => "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
        "/examplebucket/?max-uploads=1000&prefix=k&uploads=" => "<ListMultipartUploadsResult><IsTruncated>true</IsTruncated><NextKeyMarker>k</NextKeyMarker><NextUploadIdMarker>1</NextUploadIdMarker><Upload><Key>k</Key><UploadId>1</UploadId></Upload><Upload><Key>k2</Key><UploadId>9</UploadId></Upload></ListMultipartUploadsResult>",
        "/examplebucket/?key-marker=k&max-uploads=1000&prefix=k&upload-id-marker=1&uploads=" => "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated><Upload><Key>k</Key><UploadId>2</UploadId></Upload></ListMultipartUploadsResult>",
        "/examplebucket/?delete=" => "<DeleteResult xmlns=\"x\"><Error><Key>b</Key><Code>AccessDenied</Code></Error></DeleteResult>",
        _ => "",
    }.into()), async |b, seen| {
        let page = b.list("p/", "", 2).await.unwrap();
        assert!(page.more && page.objects.len() == 2);
        assert_eq!((page.objects[0].key.as_str(), page.objects[0].bytes), ("p/a&b", 5));
        assert!(!b.list("p/", "p/c", 2).await.unwrap().more);
        assert_eq!(b.unfinished("k").await.unwrap(), ["1", "2"]);
        let e = b.remove_all(&["a<".into(), "b".into()]).await.unwrap_err();
        assert_eq!(e.code(), "AccessDenied");
        assert!(seen().last().unwrap().2.contains("<Object><Key>a&lt;</Key></Object><Object><Key>b</Key></Object>"));
        b.remove("a", Some("v/1")).await.unwrap();
        assert_eq!(seen().last().unwrap().1, "/examplebucket/a?versionId=v%2F1");
    });
}

#[test]
fn sizes_come_from_the_head_and_large_objects_are_refused() {
    against(|_, _, target| (if target.ends_with("gone") { 404 } else { 200 }, if target.contains("uploadId") { "<Error><Code>NoSuchUpload</Code></Error>".into() } else { "12345".into() }), async |b, _| {
        assert_eq!(b.size("k").await.unwrap(), 5);
        assert_eq!(b.size("gone").await.unwrap_err().status(), 404);
        assert!(matches!(b.get("k", 4).await.unwrap_err(), Error::Io(e) if e.kind() == io::ErrorKind::FileTooLarge));
        assert!(b.begin("k").await.is_err(), "an answer without an ID");
    });
}
