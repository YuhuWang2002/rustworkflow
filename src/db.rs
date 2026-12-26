use anyhow::{Context, Result, anyhow, ensure};
use aws_lc_rs::hmac;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    AeadCore, KeyInit, XChaCha20Poly1305,
    aead::{Aead, OsRng, Payload},
};
use deadpool_postgres::{Manager, Pool, Runtime};
use serde_json::{Value, json};
use std::{env, time::Duration};
use tokio_postgres_rustls::MakeRustlsConnect;
use uuid::Uuid;

#[derive(Clone)]
pub struct Db {
    pub pool: Pool,
    cipher: XChaCha20Poly1305,
    replay_key: hmac::Key,
}

pub fn new_id() -> String {
    URL_SAFE_NO_PAD.encode(&Uuid::new_v4().as_bytes()[..12])
}

impl Db {
    pub async fn connect() -> Result<Self> {
        let key =
            env::var("N8N_ENCRYPTION_KEY").context("set N8N_ENCRYPTION_KEY to 64 hex digits")?;
        ensure!(
            key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
            "N8N_ENCRYPTION_KEY must be 64 hex digits"
        );
        let bytes: Vec<u8> = (0..64)
            .step_by(2)
            .map(|i| u8::from_str_radix(&key[i..i + 2], 16).unwrap())
            .collect();
        let cipher = XChaCha20Poly1305::new_from_slice(&bytes).unwrap();
        let (config, tls) = Self::pg_config()?;
        let pool = Pool::builder(Manager::new(config, tls))
            .max_size(16)
            .runtime(Runtime::Tokio1)
            .wait_timeout(Some(Duration::from_secs(8)))
            .create_timeout(Some(Duration::from_secs(8)))
            .build()?;
        let master = hmac::Key::new(hmac::HMAC_SHA256, &bytes);
        let derived = hmac::sign(&master, b"rustflow/idempotency/v1");
        let replay_key = hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref());
        let db = Self {
            pool,
            cipher,
            replay_key,
        };
        db.migrate().await?;
        Ok(db)
    }

    fn pg_config() -> Result<(tokio_postgres::Config, MakeRustlsConnect)> {
        let mut config: tokio_postgres::Config = env::var("DATABASE_URL")
            .context("set DATABASE_URL")?
            .parse()
            .context("invalid DATABASE_URL")?;
        config.connect_timeout(Duration::from_secs(5));
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::aws_lc_rs::default_provider().into(),
        )
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        Ok((config, MakeRustlsConnect::new(tls)))
    }

    // LISTEN belongs to a single session. Never return this connection to the pool.
    pub async fn watch_outbox(wake: &tokio::sync::Notify) -> Result<()> {
        let (mut config, tls) = Self::pg_config()?;
        config.application_name("rustflow-outbox");
        let (client, mut conn) = config.connect(tls).await?;
        let subscribe = client.batch_execute("LISTEN rustflow_outbox");
        tokio::pin!(subscribe);
        let mut ready = false;
        loop {
            tokio::select! {
                result=&mut subscribe, if !ready=>{
                    result?;
                    ready=true;
                    // Catch writes committed before LISTEN became effective.
                    wake.notify_one();
                }
                msg=std::future::poll_fn(|cx|conn.poll_message(cx))=>match msg {
                    Some(Ok(tokio_postgres::AsyncMessage::Notification(_)))=>wake.notify_one(),
                    Some(Ok(_))=>{},
                    Some(Err(err))=>return Err(err.into()),
                    None=>return Err(anyhow!("outbox session closed")),
                }
            }
        }
    }

    async fn migrate(&self) -> Result<()> {
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        tx.batch_execute(
            "SELECT pg_advisory_xact_lock(710483920);
            CREATE TABLE IF NOT EXISTS rf_migrations(version int PRIMARY KEY);",
        )
        .await?;
        let version: i32 = tx
            .query_one("SELECT COALESCE(MAX(version),0) FROM rf_migrations", &[])
            .await?
            .get(0);
        ensure!(version <= 4, "database schema newer than this binary");
        if version < 1 {
            tx.batch_execute(include_str!("../migrations/001_init.sql"))
                .await?;
            let check = self.seal("_check", &json!("rustflow"))?;
            tx.execute("INSERT INTO rf_settings(key_check) VALUES ($1)", &[&check])
                .await?;
            tx.execute("INSERT INTO rf_migrations VALUES (1)", &[])
                .await?;
        }
        if version < 2 {
            tx.batch_execute(include_str!("../migrations/002_replay.sql"))
                .await?;
            tx.execute("INSERT INTO rf_migrations VALUES (2)", &[])
                .await?;
        }
        if version < 3 {
            tx.batch_execute(include_str!("../migrations/003_streams.sql"))
                .await?;
            tx.execute("INSERT INTO rf_migrations VALUES (3)", &[])
                .await?;
        }
        if version < 4 {
            tx.batch_execute(include_str!("../migrations/004_credentials.sql"))
                .await?;
            tx.execute("INSERT INTO rf_migrations VALUES (4)", &[])
                .await?;
        }
        let check: Vec<u8> = tx
            .query_one("SELECT key_check FROM rf_settings", &[])
            .await?
            .get(0);
        ensure!(
            self.open("_check", &check).ok() == Some(json!("rustflow")),
            "N8N_ENCRYPTION_KEY does not match the cluster"
        );
        tx.commit().await?;
        Ok(())
    }

    pub fn fingerprint(&self, path: &str, body: &Value) -> Result<Vec<u8>> {
        Ok(
            hmac::sign(&self.replay_key, &serde_json::to_vec(&(path, body))?)
                .as_ref()
                .to_vec(),
        )
    }

    pub fn seal(&self, id: &str, data: &Value) -> Result<Vec<u8>> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let mut bytes = nonce.to_vec();
        bytes.extend(
            self.cipher
                .encrypt(
                    &nonce,
                    Payload {
                        msg: &serde_json::to_vec(data)?,
                        aad: id.as_bytes(),
                    },
                )
                .map_err(|_| anyhow!("cannot encrypt credential"))?,
        );
        Ok(bytes)
    }

    pub fn open(&self, id: &str, bytes: &[u8]) -> Result<Value> {
        ensure!(bytes.len() >= 40, "invalid ciphertext");
        let data = self
            .cipher
            .decrypt(
                bytes[..24].into(),
                Payload {
                    msg: &bytes[24..],
                    aad: id.as_bytes(),
                },
            )
            .map_err(|_| anyhow!("cannot decrypt credential"))?;
        Ok(serde_json::from_slice(&data)?)
    }
}
