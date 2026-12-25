//! Body limits, and files bigger than one request should be.
use mote::{
    http::{self, Body, Ctx, Limits, Reply, Req},
    log::{self, F},
};
use mote_pg::{self as pg, Error, Param};
use std::time::Duration;

const MIGRATIONS: &[(i64, &str)] = &[(1, "CREATE TABLE parts (upload text, part int4, bytes bytea NOT NULL, PRIMARY KEY (upload, part))")];

/// The largest body of any route, and the time a client has to send it. The engine answers 413 or 408
/// before the app sees anything. The default is 1 MB in 10 seconds. A body is held in memory whole.
const LIMITS: Limits = Limits { body_bytes: 4 << 20, request_time: Duration::from_secs(30) };
/// What one JSON write of this app may be.
const JSON: usize = 16 << 10;
/// One upload: at most 64 parts of 4 MB.
const PARTS: i32 = 64;

fn text(status: u16, body: &'static str) -> Reply {
    Reply { status, ctype: "text/plain", extra: "", body: Body::Static(body.as_bytes()) }
}

async fn route(r: &Req<'_>, _: &mut Ctx) -> Reply {
    // Every route that writes starts from a small limit; only the upload is allowed the large one.
    if let Some(rest) = r.path.strip_prefix("/api/uploads/")
        && r.method == "PUT"
    {
        return put(rest, r.body).await;
    }
    if r.body.len() > JSON {
        return text(413, "too large");
    }
    match (r.method, r.path) {
        ("POST", "/api/notes") => text(201, "made"),
        _ => text(404, "not found"),
    }
}

/// `PUT /api/uploads/{id}/{part}` with the raw bytes. The client cuts the file, numbers the parts from 0
/// and may send any of them again. Check who owns `id` before this in an app with users.
async fn put(rest: &str, bytes: &[u8]) -> Reply {
    let Some((upload, part)) = rest.split_once('/').and_then(|(u, p)| Some((u, p.parse::<i32>().ok()?))) else { return text(404, "not found") };
    if upload.is_empty() || upload.len() > 64 || !(0..PARTS).contains(&part) {
        return text(400, "bad upload or part");
    }
    match save(upload, part, bytes).await {
        Ok(()) => text(204, ""),
        Err(e) => {
            log::event("error", "upload failed", &[("error", F::S(&e.to_string()))]);
            text(500, "something went wrong")
        }
    }
}

async fn save(upload: &str, part: i32, bytes: &[u8]) -> Result<(), Error> {
    let sql = "INSERT INTO parts (upload, part, bytes) VALUES ($1, $2, $3) ON CONFLICT (upload, part) DO UPDATE SET bytes = excluded.bytes";
    pg::get().await?.query(sql, &[Param::Text(upload), Param::Int4(part), Param::Bytea(bytes)], |_| {}).await?;
    Ok(())
}

/// `http::serve` takes the default limits; this takes the app's own.
async fn serve(listen: &str) -> std::io::Result<()> {
    http::serve_with_limits(listen, LIMITS, &route).await
}

#[test]
fn example() {
    use mote::{client, rt};
    pg::test::run(async |schema| {
        pg::configure(schema.url().to_owned().leak(), 2);
        pg::migrate(&mut *pg::get().await?, MIGRATIONS).await?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let listen: &'static str = format!("127.0.0.1:{port}").leak();
        rt::spawn(async move { serve(listen).await.unwrap() });

        let status = async |line: &str, body: &[u8]| {
            let io = loop {
                match client::dial("127.0.0.1", port).await {
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => rt::sleep(Duration::from_millis(1)).await,
                    io => break io.unwrap(),
                }
            };
            let mut request = format!("{line} HTTP/1.1\r\nhost: x\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", body.len()).into_bytes();
            request.extend_from_slice(body);
            client::send(io, &request).await.unwrap().status
        };
        assert_eq!(status("POST /api/notes", &[b'x'; 100]).await, 201);
        assert_eq!(status("POST /api/notes", &vec![b'x'; JSON + 1]).await, 413);
        assert_eq!(status("PUT /api/uploads/a1/0", &vec![7; 2 << 20]).await, 204);
        assert_eq!(status("PUT /api/uploads/a1/0", &vec![8; 2 << 20]).await, 204);
        assert_eq!(status("PUT /api/uploads/a1/64", b"x").await, 400);
        let mut size = 0;
        pg::get().await?.query("SELECT sum(length(bytes)) FROM parts WHERE upload = 'a1'", &[], |mut row| size = row.int8().ok().flatten().unwrap_or_default()).await?;
        assert_eq!(size, 2 << 20);
        Ok(())
    });
}
