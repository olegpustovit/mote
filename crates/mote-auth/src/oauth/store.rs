//! All writes for a client take its row lock first. That orders consent, issuance, replay and removal
//! even across processes. Token checks use a single statement and take no lock on the client.
use super::{ActiveConnection, Connection, Identity, OAuth, input::Registration};
use crate::encode::{base64url, random, secret};
use mote::hash::{hmac_sha256, sha256};
use mote_pg::{self as pg, Param::{self, *}, Pg, Row};

fn text<'a>(r: &mut Row<'a>) -> &'a str { r.text().expect("OAuth text column").expect("OAuth required column") }
fn owned(r: &mut Row<'_>) -> String { text(r).to_owned() }
fn number(r: &mut Row<'_>) -> i64 { r.int8().expect("OAuth bigint column").expect("OAuth required column") }
fn boolean(r: &mut Row<'_>) -> bool { r.bool().expect("OAuth bool column").expect("OAuth required column") }
fn digest(r: &mut Row<'_>) -> [u8; 32] { r.bytea().unwrap().unwrap().try_into().expect("OAuth digest") }
fn timestamp(r: &mut Row<'_>) -> Option<i64> { r.timestamptz().expect("OAuth timestamp column") }

pub(super) struct Client { pub name: String, pub redirects: Vec<String> }
pub(super) struct Consent {
    pub redirect: String,
    pub state: Option<String>,
    pub challenge: [u8; 32],
}

pub(super) struct Tokens { pub access: String, pub refresh: Option<String>, pub seconds: i64 }
impl Tokens {
    fn first(refresh: bool) -> std::io::Result<Self> {
        Ok(Self { access: secret()?, refresh: refresh.then(secret).transpose()?, seconds: 3600 })
    }

    // To deliver the same successor after a lost response, use the presented old credential as
    // the HMAC key with a fresh random salt and separate labels. A database dump has no HMAC key.
    fn rotated(old: &str, salt: &[u8; 32], seconds: i64) -> Self {
        let mut input = [0; 33];
        input[1..].copy_from_slice(salt);
        let access = base64url(&hmac_sha256(old.as_bytes(), &input));
        input[0] = 1;
        let refresh = Some(base64url(&hmac_sha256(old.as_bytes(), &input)));
        Self { access, refresh, seconds }
    }

    async fn save(&self, db: &mut Pg, grant: &[u8; 32], generation: i64) -> Result<(), pg::Error> {
        let access = sha256(self.access.as_bytes());
        let refresh = self.refresh.as_ref().map(|t| sha256(t.as_bytes()));
        run(db, "INSERT INTO mote_oauth_tokens (access_hash, refresh_hash, grant_hash, generation) VALUES ($1, $2::bytea, $3, $4::int)",
            &[Bytea(&access), refresh.as_ref().map_or(Null, |h| Bytea(h)), Bytea(grant), Int8(generation)]).await?;
        Ok(())
    }
}

/// A statement without rows to read. Every closure given to `query` compiles the whole of it once more, 3 KB each.
async fn run(db: &mut Pg, sql: &'static str, params: &[Param<'_>]) -> Result<u32, pg::Error> { db.query(sql, params, |_| {}).await }

async fn lock(db: &mut Pg, issuer: &str, client: &str) -> Result<bool, pg::Error> {
    Ok(run(db, "SELECT 1 FROM mote_oauth_clients WHERE id = $1 AND issuer = $2 FOR UPDATE",
        &[Text(client), Text(issuer)]).await? == 1)
}

async fn delete_grant(db: &mut Pg, grant: &[u8; 32]) -> Result<(), pg::Error> {
    run(db, "DELETE FROM mote_oauth_grants WHERE code_hash = $1", &[Bytea(grant)]).await?;
    Ok(())
}

async fn prune(db: &mut Pg, issuer: &str) -> Result<(), pg::Error> {
    // A separate statement after locking observes any consent or grant committed before the lock.
    let mut clients = Vec::new();
    db.query("SELECT id FROM mote_oauth_clients WHERE issuer = $1 FOR UPDATE SKIP LOCKED",
        &[Text(issuer)], |mut r| clients.push(owned(&mut r))).await?;
    if clients.is_empty() { return Ok(()) }
    let clients: Vec<&str> = clients.iter().map(String::as_str).collect();
    let bound = &[TextArray(&clients)];
    run(db, "DELETE FROM mote_oauth_consent WHERE client = ANY($1) AND expires_at <= statement_timestamp()", bound).await?;
    run(db, "DELETE FROM mote_oauth_grants g USING mote_oauth_connections c
        WHERE c.id = g.connection AND c.client = ANY($1) AND g.expires_at <= statement_timestamp()", bound).await?;
    run(db, "DELETE FROM mote_oauth_connections c WHERE c.client = ANY($1)
        AND coalesce(c.last_used, c.created_at) < statement_timestamp() - interval '24 hours'
        AND NOT EXISTS (SELECT 1 FROM mote_oauth_grants g WHERE g.connection = c.id)", bound).await?;
    run(db, "DELETE FROM mote_oauth_clients c WHERE c.id = ANY($1)
        AND c.created_at < statement_timestamp() - interval '24 hours'
        AND NOT EXISTS (SELECT 1 FROM mote_oauth_connections n WHERE n.client = c.id)
        AND NOT EXISTS (SELECT 1 FROM mote_oauth_consent p WHERE p.client = c.id)", bound).await?;
    Ok(())
}

async fn evict_unused_client(db: &mut Pg, issuer: Param<'_>) -> Result<bool, pg::Error> {
    let mut candidates = Vec::new();
    db.query("SELECT id FROM mote_oauth_clients c WHERE c.issuer = $1
        AND c.created_at < statement_timestamp() - interval '10 minutes'
        AND NOT EXISTS (SELECT 1 FROM mote_oauth_connections n WHERE n.client = c.id)
        AND NOT EXISTS (SELECT 1 FROM mote_oauth_consent p WHERE p.client = c.id AND p.expires_at > statement_timestamp())
        ORDER BY c.created_at, c.id LIMIT 8 FOR UPDATE SKIP LOCKED", &[issuer], |mut r| candidates.push(owned(&mut r))).await?;
    if candidates.is_empty() { return Ok(false) }
    let ids: Vec<&str> = candidates.iter().map(String::as_str).collect();
    // Recheck with a fresh snapshot after locking. A sign-in could have committed after the first snapshot.
    Ok(run(db, "DELETE FROM mote_oauth_clients WHERE id = (
        SELECT id FROM mote_oauth_clients c WHERE c.id = ANY($1)
        AND NOT EXISTS (SELECT 1 FROM mote_oauth_connections n WHERE n.client = c.id)
        AND NOT EXISTS (SELECT 1 FROM mote_oauth_consent p WHERE p.client = c.id AND p.expires_at > statement_timestamp())
        ORDER BY c.created_at, c.id LIMIT 1
    ) RETURNING 1", &[TextArray(&ids)]).await? == 1)
}

impl OAuth {
    /// Removes expired grants, stale pending requests and unused registrations for this issuer.
    /// Dynamic registration also performs cleanup. Call this from an app job if it rarely registers clients.
    pub async fn prune(&self) -> Result<(), pg::Error> {
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        prune(&mut tx, &self.config.public_url).await?;
        tx.commit().await
    }

    pub(super) async fn save_client(&self, id: &str, registration: &Registration) -> Result<bool, pg::Error> {
        let issuer = Text(&self.config.public_url);
        let mut db = pg::get().await?;
        // Others may have been refused while this one waited.
        if self.full() { return Ok(false) }
        let mut tx = db.transaction().await?;
        run(&mut tx, "SELECT pg_advisory_xact_lock(2938815621)", &[]).await?;
        let mut quota = (false, false, false);
        tx.query("SELECT count(*) < 10000,
            count(*) FILTER (WHERE created_at > statement_timestamp() - interval '1 minute') < 100,
            date_trunc('minute', max(created_at)) IS DISTINCT FROM date_trunc('minute', statement_timestamp())
            FROM mote_oauth_clients WHERE issuer = $1", &[issuer], |mut r| {
                quota = (boolean(&mut r), boolean(&mut r), boolean(&mut r));
            }).await?;
        let (mut capacity, rate, new_minute) = quota;
        if rate && new_minute {
            prune(&mut tx, &self.config.public_url).await?;
            if !capacity {
                tx.query("SELECT count(*) < 10000 FROM mote_oauth_clients WHERE issuer = $1", &[issuer],
                    |mut r| capacity = boolean(&mut r)).await?;
            }
        }
        if rate && !capacity { capacity = evict_unused_client(&mut tx, issuer).await?; }
        let room = capacity && rate;
        if room {
            let redirects: Vec<&str> = registration.redirects.iter().map(String::as_str).collect();
            run(&mut tx, "INSERT INTO mote_oauth_clients (id, issuer, name, redirects, refresh) VALUES ($1,$2,$3,$4,$5)",
                &[Text(id), issuer, Text(&registration.name), TextArray(&redirects), Bool(registration.refresh)]).await?;
        }
        tx.commit().await?;
        if !room { *self.full.lock().unwrap() = Some(std::time::Instant::now()); }
        Ok(room)
    }

    pub(super) async fn client(&self, client: &str) -> Result<Option<Client>, pg::Error> {
        let mut result = None;
        pg::get().await?.query("SELECT name, redirects FROM mote_oauth_clients WHERE id = $1 AND issuer = $2",
            &[Text(client), Text(&self.config.public_url)], |mut r| {
                let name = owned(&mut r);
                let redirects = r.text_array().unwrap().unwrap().map(|s| s.unwrap().unwrap().to_owned()).collect();
                result = Some(Client { name, redirects });
            }).await?;
        Ok(result)
    }

    pub(super) async fn save_consent(&self, client: &str, subject: &str, hash: &[u8; 32], consent: &Consent) -> Result<bool, pg::Error> {
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        let mut n = 0;
        if lock(&mut tx, &self.config.public_url, client).await? {
            run(&mut tx, "DELETE FROM mote_oauth_consent WHERE client = $1 AND expires_at <= clock_timestamp()", &[Text(client)]).await?;
            n = run(&mut tx, "INSERT INTO mote_oauth_consent (hash, client, resource, scope, subject, redirect, state, challenge)
                SELECT $1,$2,$3,$4,$5,$6,$7::text,$8 WHERE (SELECT count(*) FROM mote_oauth_consent WHERE client = $2 AND subject = $5) < 64 RETURNING 1",
                &[Bytea(hash), Text(client), Text(&self.config.resource_url), Text(&self.config.scope), Text(subject),
                  Text(&consent.redirect), consent.state.as_deref().map_or(Null, Text), Bytea(&consent.challenge)]).await?;
        }
        tx.commit().await?;
        Ok(n == 1)
    }

    pub(super) async fn decide(&self, client: &str, subject: &str, nonce: &[u8; 32], code: &[u8; 32], allow: bool) -> Result<Option<Consent>, pg::Error> {
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        let mut result = None;
        if lock(&mut tx, &self.config.public_url, client).await? {
            // Stays for ten seconds, for a second click, or until the code is redeemed.
            tx.query("UPDATE mote_oauth_consent SET expires_at = least(expires_at, clock_timestamp() + interval '10 seconds')
                WHERE hash = $1 AND client = $2 AND resource = $3 AND scope = $4
                AND subject = $5 AND expires_at > clock_timestamp() RETURNING redirect, state, challenge",
                &[Bytea(nonce), Text(client), Text(&self.config.resource_url), Text(&self.config.scope), Text(subject)], |mut r| {
                    result = Some(Consent { redirect: owned(&mut r), state: r.text().unwrap().map(str::to_owned), challenge: digest(&mut r) });
                }).await?;
            let again = result.is_some() && run(&mut tx, "SELECT 1 FROM mote_oauth_grants WHERE code_hash = $1", &[Bytea(code)]).await? == 1;
            if !allow && result.is_some() {
                // Also takes back what an earlier click allowed.
                delete_grant(&mut tx, code).await?;
                run(&mut tx, "DELETE FROM mote_oauth_consent WHERE hash = $1", &[Bytea(nonce)]).await?;
            } else if let Some(consent) = &result && !again {
                let mut connection = 0;
                tx.query("WITH connected AS (
                    INSERT INTO mote_oauth_connections (client, resource, subject) VALUES ($1,$2,$3)
                    ON CONFLICT (client, resource, subject) DO UPDATE SET subject = excluded.subject RETURNING id
                ) INSERT INTO mote_oauth_grants (code_hash, connection, scope, redirect, challenge)
                    SELECT $4, id, $5, $6, $7 FROM connected RETURNING connection",
                    &[Text(client), Text(&self.config.resource_url), Text(subject), Bytea(code), Text(&self.config.scope),
                      Text(&consent.redirect), Bytea(&consent.challenge)], |mut r| connection = number(&mut r)).await?;
                // Connected clients are never evicted, so without a limit one person could hold every registration.
                // Other clients' rows are not locked here, so one that is in use at this moment is passed over.
                run(&mut tx, "DELETE FROM mote_oauth_grants WHERE code_hash IN (SELECT code_hash FROM mote_oauth_grants
                    WHERE connection = $1 ORDER BY code_expires DESC, code_hash OFFSET 32)", &[Int8(connection)]).await?;
                run(&mut tx, "DELETE FROM mote_oauth_connections WHERE id IN (SELECT id FROM mote_oauth_connections
                    WHERE subject = $2 AND resource = $3 ORDER BY id = $1 DESC, coalesce(last_used, created_at) DESC, id DESC
                    OFFSET 100 FOR UPDATE SKIP LOCKED)", &[Int8(connection), Text(subject), Text(&self.config.resource_url)]).await?;
            }
        }
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn exchange(&self, client: &str, code: &[u8; 32], verifier: &[u8; 32], redirect: Option<&str>) -> Result<Option<Tokens>, pg::Error> {
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        let mut result = None;
        if lock(&mut tx, &self.config.public_url, client).await? {
            let mut found = None;
            tx.query("SELECT g.challenge, g.used, g.code_expires > clock_timestamp(), n.refresh
                FROM mote_oauth_grants g JOIN mote_oauth_connections c ON c.id = g.connection JOIN mote_oauth_clients n ON n.id = c.client
                WHERE g.code_hash = $1 AND c.client = $2 AND c.resource = $3 AND g.scope = $4 AND ($5::text IS NULL OR redirect = $5)",
                &[Bytea(code), Text(client), Text(&self.config.resource_url), Text(&self.config.scope), redirect.map_or(Null, Text)], |mut r| {
                    found = Some((digest(&mut r), boolean(&mut r), boolean(&mut r), boolean(&mut r)));
                }).await?;
            if let Some((challenge, used, live, refresh)) = found
                && std::hint::black_box(challenge.iter().zip(verifier).fold(0, |diff, (a, b)| diff | (a ^ b))) == 0 {
                if used { delete_grant(&mut tx, code).await?; }
                else if live {
                    let tokens = Tokens::first(refresh)?;
                    run(&mut tx, "UPDATE mote_oauth_grants SET used = true,
                        expires_at = clock_timestamp() + CASE WHEN $2 THEN interval '90 days 1 hour' ELSE interval '1 hour 1 minute' END
                        WHERE code_hash = $1", &[Bytea(code), Bool(refresh)]).await?;
                    tokens.save(&mut tx, code, 0).await?;
                    // From now on the consent page would only give a spent code.
                    run(&mut tx, "DELETE FROM mote_oauth_consent WHERE client = $1 AND challenge = $2 AND expires_at <= clock_timestamp() + interval '10 seconds'",
                        &[Text(client), Bytea(&challenge)]).await?;
                    result = Some(tokens);
                }
            }
        }
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn rotate(&self, client: &str, old: &str) -> Result<Option<Tokens>, pg::Error> {
        let hash = sha256(old.as_bytes());
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        let mut result = None;
        if lock(&mut tx, &self.config.public_url, client).await? {
            let mut found = None;
            tx.query("SELECT t.grant_hash, t.generation::bigint, t.salt,
                coalesce(t.rotated_at > clock_timestamp() - interval '10 seconds' AND s.rotated_at IS NULL,
                         false) AND s.generation IS NOT NULL,
                greatest(0, floor(extract(epoch FROM s.expires_at - clock_timestamp())))::bigint,
                g.expires_at > clock_timestamp() + interval '1 hour'
                FROM mote_oauth_tokens t JOIN mote_oauth_grants g ON g.code_hash = t.grant_hash
                JOIN mote_oauth_connections c ON c.id = g.connection
                LEFT JOIN mote_oauth_tokens s ON s.grant_hash = t.grant_hash AND s.generation = t.generation + 1
                WHERE t.refresh_hash = $1 AND c.client = $2 AND c.resource = $3 AND g.scope = $4",
                &[Bytea(&hash), Text(client), Text(&self.config.resource_url), Text(&self.config.scope)], |mut r| {
                    let (grant, generation) = (digest(&mut r), number(&mut r));
                    let salt = r.bytea().unwrap().map(|s| <[u8; 32]>::try_from(s).expect("OAuth retry salt"));
                    found = Some((grant, generation, salt, boolean(&mut r), number(&mut r), boolean(&mut r)));
                }).await?;
            if let Some((grant, generation, salt, retry, seconds, live)) = found {
                match salt {
                    Some(salt) if retry && live => result = Some(Tokens::rotated(old, &salt, seconds)),
                    Some(_) => delete_grant(&mut tx, &grant).await?,
                    None if !live => {},
                    None if generation >= 10_000 => delete_grant(&mut tx, &grant).await?,
                    None => {
                        let salt = random()?;
                        let tokens = Tokens::rotated(old, &salt, 3600);
                        tokens.save(&mut tx, &grant, generation + 1).await?;
                        // The salt before this one has done its work. Left there, the salts and one old token would give
                        // every later one. Zeros still say that the token was used.
                        run(&mut tx, "UPDATE mote_oauth_tokens SET salt = CASE generation WHEN $2::int THEN $3 ELSE $4 END,
                            rotated_at = CASE generation WHEN $2::int THEN clock_timestamp() ELSE rotated_at END
                            WHERE grant_hash = $1 AND generation IN ($2::int, $2::int - 1)",
                            &[Bytea(&grant), Int8(generation), Bytea(&salt), Bytea(&[0; 32])]).await?;
                        result = Some(tokens);
                    }
                }
            }
        }
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn revoke(&self, client: &str, hash: &[u8; 32]) -> Result<(), pg::Error> {
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        if lock(&mut tx, &self.config.public_url, client).await? {
            run(&mut tx, "DELETE FROM mote_oauth_grants g USING mote_oauth_tokens t, mote_oauth_connections c
                WHERE (t.refresh_hash = $1 OR t.access_hash = $1) AND g.code_hash = t.grant_hash AND c.id = g.connection
                AND c.client = $2 AND c.resource = $3 AND g.scope = $4",
                &[Bytea(hash), Text(client), Text(&self.config.resource_url), Text(&self.config.scope)]).await?;
        }
        tx.commit().await
    }

    pub(super) async fn identity(&self, hash: &[u8; 32]) -> Result<Option<Identity>, pg::Error> {
        let mut identity = None;
        pg::get().await?.query("WITH found AS MATERIALIZED (
            SELECT c.id, c.subject, c.client, n.name FROM mote_oauth_tokens t
            JOIN mote_oauth_grants g ON g.code_hash = t.grant_hash JOIN mote_oauth_connections c ON c.id = g.connection
            JOIN mote_oauth_clients n ON n.id = c.client WHERE t.access_hash = $1 AND t.expires_at > statement_timestamp()
            AND n.issuer = $2 AND c.resource = $3 AND g.scope = $4
        ), touched AS (
            UPDATE mote_oauth_connections c SET last_used = statement_timestamp() FROM found f WHERE c.id = f.id
            AND (c.last_used IS NULL OR c.last_used <= statement_timestamp() - interval '1 hour')
        ) SELECT subject, client, name FROM found",
            &[Bytea(hash), Text(&self.config.public_url), Text(&self.config.resource_url), Text(&self.config.scope)], |mut r| {
                identity = Some(Identity { subject: owned(&mut r), client_id: owned(&mut r), client_name: owned(&mut r) });
            }).await?;
        Ok(identity)
    }

    /// Calls back once per client connected to this subject and resource, most recent connections first.
    pub async fn connections(&self, subject: &str, mut visit: impl FnMut(Connection<'_>)) -> Result<u32, pg::Error> {
        pg::get().await?.query("SELECT n.id, n.name, c.created_at, c.last_used FROM mote_oauth_connections c
            JOIN mote_oauth_clients n ON n.id = c.client WHERE c.subject = $1 AND c.resource = $2 AND n.issuer = $3
            ORDER BY c.created_at DESC, c.id DESC",
            &[Text(subject), Text(&self.config.resource_url), Text(&self.config.public_url)], |mut r| {
                visit(Connection { id: text(&mut r), name: text(&mut r), created: timestamp(&mut r).unwrap(), last_used: timestamp(&mut r) });
            }).await
    }

    /// Lists at most the given number of active connections for the subject, newest first.
    /// The limit is capped at 100. Pending consent and expired or revoked grants do not count.
    pub async fn active_connections(&self, subject: &str, limit: u32, mut visit: impl FnMut(ActiveConnection<'_>)) -> Result<u32, pg::Error> {
        if limit == 0 { return Ok(0) }
        pg::get().await?.query("SELECT n.id, n.name, c.created_at, c.last_used, live.expires FROM mote_oauth_connections c
            JOIN mote_oauth_clients n ON n.id = c.client
            CROSS JOIN LATERAL (SELECT max(g.expires_at) AS expires FROM mote_oauth_grants g
                WHERE g.connection = c.id AND g.scope = $4 AND g.used AND g.expires_at > statement_timestamp()) live
            WHERE c.subject = $1 AND c.resource = $2 AND n.issuer = $3 AND live.expires IS NOT NULL
            ORDER BY c.created_at DESC, c.id DESC LIMIT $5",
            &[Text(subject), Text(&self.config.resource_url), Text(&self.config.public_url), Text(&self.config.scope), Int8(i64::from(limit.min(100)))], |mut r| {
                let connection = Connection { id: text(&mut r), name: text(&mut r), created: timestamp(&mut r).unwrap(), last_used: timestamp(&mut r) };
                visit(ActiveConnection { connection, expires: timestamp(&mut r).unwrap() });
            }).await
    }

    /// Disconnects a client for this subject and resource, including all pending consents, codes and tokens.
    pub async fn disconnect(&self, subject: &str, client: &str) -> Result<bool, pg::Error> {
        let mut db = pg::get().await?;
        let mut tx = db.transaction().await?;
        let mut connected = false;
        if lock(&mut tx, &self.config.public_url, client).await? {
            let p = &[Text(client), Text(subject), Text(&self.config.resource_url)];
            run(&mut tx, "DELETE FROM mote_oauth_consent WHERE client = $1 AND subject = $2 AND resource = $3", p).await?;
            connected = run(&mut tx, "DELETE FROM mote_oauth_connections WHERE client = $1 AND subject = $2 AND resource = $3 RETURNING 1", p).await? != 0;
        }
        tx.commit().await?;
        Ok(connected)
    }
}
