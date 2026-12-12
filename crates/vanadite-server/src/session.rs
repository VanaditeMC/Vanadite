//! One client connection from handshake to play.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::mpsc;
use vanadite_packets::configuration::{self as cfg, ClientInformationData, KnownPack};
use vanadite_packets::handshake::{Intention, intent};
use vanadite_packets::login::{self, options};
use vanadite_packets::status;
use vanadite_packets::{GameProfile, Packet, ids, split_payload};
use vanadite_protocol::frame::CompressionSettings;
use vanadite_protocol::nbt::Text;
use vanadite_protocol::types::ByteArray;
use vanadite_protocol::{ProtocolError, VarInt};

use crate::auth;
use crate::game::io::{Inbound, NewPlayer, Outbound, PlayerSink, decode_play};
use crate::net::{Conn, ConnReader, ConnWriter, NetError};
use crate::shared::Shared;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

pub async fn handle(stream: TcpStream, shared: Arc<Shared>) {
    let peer = stream
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "?".into());
    let mut conn = Conn::new(stream);
    match run(&mut conn, &shared, &peer).await {
        Ok(Some((profile, info))) => play(conn, shared, profile, info).await,
        Ok(None) => {}
        Err(NetError::Closed | NetError::Timeout) => {
            tracing::debug!(%peer, "connection closed before play")
        }
        Err(e) => tracing::debug!(%peer, "connection failed: {e}"),
    }
}

fn expect<P: Packet>(payload: &[u8], state: &'static str) -> Result<P, NetError> {
    let (id, body) = split_payload(payload)?;
    if id != P::ID {
        return Err(ProtocolError::UnknownPacket { state, id }.into());
    }
    Ok(P::from_body(body)?)
}

async fn run(
    conn: &mut Conn,
    shared: &Shared,
    peer: &str,
) -> Result<Option<(GameProfile, Option<ClientInformationData>)>, NetError> {
    let hs: Intention = expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "handshake")?;
    match hs.intent.0 {
        intent::STATUS => {
            status(conn, shared).await?;
            Ok(None)
        }
        intent::LOGIN | intent::TRANSFER => {
            if hs.protocol_version.0 != vanadite_data::PROTOCOL_VERSION {
                let msg = format!(
                    "This server runs Minecraft {} (protocol {}). Please use that version.",
                    vanadite_data::GAME_VERSION,
                    vanadite_data::PROTOCOL_VERSION
                );
                disconnect_login(conn, &msg).await;
                return Ok(None);
            }
            let Some(profile) = login(conn, shared, peer).await? else {
                return Ok(None);
            };
            let info = configure(conn, shared).await?;
            Ok(Some((profile, info)))
        }
        other => Err(NetError::Rejected(format!(
            "unknown handshake intent {other}"
        ))),
    }
}

async fn status(conn: &mut Conn, shared: &Shared) -> Result<(), NetError> {
    let _: status::StatusRequest = expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "status")?;
    conn.send(&status::StatusResponse {
        json: shared.status_json(),
    })
    .await?;
    if let Ok(payload) = conn.recv_timeout(LOGIN_TIMEOUT).await {
        let ping: status::PingRequest = expect(&payload, "status")?;
        conn.send(&status::PongResponse { time: ping.time }).await?;
    }
    Ok(())
}

async fn disconnect_login(conn: &mut Conn, message: &str) {
    let _ = conn
        .send(&login::LoginDisconnect {
            reason_json: Text::plain(message).to_json(),
        })
        .await;
    conn.writer.shutdown().await;
}

async fn login(
    conn: &mut Conn,
    shared: &Shared,
    peer: &str,
) -> Result<Option<GameProfile>, NetError> {
    let hello: login::Hello = expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "login")?;
    if !auth::valid_name(&hello.name) {
        disconnect_login(conn, "Invalid username").await;
        return Ok(None);
    }
    if shared.is_stopping() {
        disconnect_login(conn, "Server is shutting down").await;
        return Ok(None);
    }

    let profile = match &shared.key {
        Some(key) => {
            let verify_token = auth::random_bytes::<4>();
            conn.send(&login::KeyRequest {
                server_id: String::new(),
                public_key: ByteArray(key.public_der().to_vec()),
                verify_token: ByteArray(verify_token.to_vec()),
                should_authenticate: true,
            })
            .await?;
            let resp: login::KeyResponse =
                expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "login")?;
            let secret = key.decrypt(&resp.shared_secret.0);
            let token = key.decrypt(&resp.verify_token.0);
            let (Some(secret), Some(token)) = (secret, token) else {
                return Err(NetError::Rejected("could not decrypt key response".into()));
            };
            if token != verify_token {
                return Err(NetError::Rejected("verify token mismatch".into()));
            }
            let secret: [u8; 16] = secret
                .try_into()
                .map_err(|_| NetError::Rejected("shared secret must be 16 bytes".into()))?;
            let hash = auth::server_hash("", &secret, key.public_der());
            let name = hello.name.clone();
            let result = tokio::task::spawn_blocking(move || auth::has_joined(&name, &hash))
                .await
                .map_err(|e| NetError::Rejected(e.to_string()))?;
            // 26.4: the switch to encryption is negotiated with ApplyOptions / OptionsApplied.
            conn.send(&login::ApplyOptions {
                options: options::ENCRYPTION,
            })
            .await?;
            let _: login::OptionsApplied =
                expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "login")?;
            conn.enable_encryption(&secret);
            match result {
                Ok(p) => p,
                Err(e) => {
                    tracing::info!(name = %hello.name, %peer, "login rejected: {e}");
                    disconnect_login(conn, &e.to_string()).await;
                    return Ok(None);
                }
            }
        }
        None => GameProfile {
            id: auth::offline_uuid(&hello.name),
            name: hello.name.clone(),
            properties: Vec::new(),
        },
    };

    if shared.online.load(Ordering::Acquire) >= shared.config.server.max_players as usize {
        disconnect_login(conn, "The server is full").await;
        return Ok(None);
    }

    let mut flags = 0u8;
    let threshold = shared.config.server.compression_threshold;
    if threshold >= 0 {
        conn.send(&login::SetupCompression {
            threshold: VarInt(threshold),
        })
        .await?;
        flags |= options::COMPRESSION;
    }
    conn.send(&login::LoginFinished {
        profile: profile.clone(),
        session_id: shared.session_id,
        options: flags,
    })
    .await?;

    // The acknowledgement may arrive in either framing depending on when the client switches.
    let frame = conn.reader.recv_raw().await?;
    let is_ack = frame == [ids::login::serverbound::LOGIN_ACKNOWLEDGED as u8]
        || frame == [0, ids::login::serverbound::LOGIN_ACKNOWLEDGED as u8];
    if !is_ack {
        return Err(NetError::Rejected("expected login acknowledgement".into()));
    }
    if threshold >= 0 {
        conn.reader.enable_compression(threshold as usize);
        conn.writer.enable_compression(CompressionSettings {
            threshold: threshold as usize,
            level: shared.config.server.compression_level,
        });
    }
    tracing::info!(name = %profile.name, uuid = %profile.id, %peer, "player logged in");
    Ok(Some(profile))
}

async fn configure(
    conn: &mut Conn,
    shared: &Shared,
) -> Result<Option<ClientInformationData>, NetError> {
    use ids::configuration::serverbound as sb;
    let mut brand = Vec::new();
    vanadite_protocol::codec::write_string(&mut brand, "Vanadite");
    conn.writer.queue(
        &cfg::ClientboundCustomPayload {
            channel: "minecraft:brand".into(),
            data: vanadite_protocol::types::RemainingBytes(brand),
        }
        .to_payload(),
    );
    conn.writer.queue(
        &cfg::UpdateEnabledFeatures {
            features: vec!["minecraft:vanilla".into()],
        }
        .to_payload(),
    );
    conn.writer.queue(
        &cfg::ClientboundSelectKnownPacks {
            packs: vec![core_pack()],
        }
        .to_payload(),
    );
    conn.writer.flush().await?;

    let mut info = None;
    let mut registries_sent = false;
    loop {
        let payload = conn.recv_timeout(LOGIN_TIMEOUT).await?;
        let (id, body) = split_payload(&payload)?;
        match id {
            sb::CLIENT_INFORMATION => info = Some(cfg::ClientInformation::from_body(body)?.info),
            sb::CUSTOM_PAYLOAD | sb::KEEP_ALIVE => {}
            sb::SELECT_KNOWN_PACKS if !registries_sent => {
                let packs = cfg::ServerboundSelectKnownPacks::from_body(body)?.packs;
                if !packs.contains(&core_pack()) {
                    let reason = Text::plain(format!(
                        "Your client does not provide the vanilla {} data this server relies on.",
                        vanadite_data::GAME_VERSION
                    ));
                    conn.send(&cfg::ConfigurationDisconnect {
                        reason: reason.into(),
                    })
                    .await?;
                    conn.writer.shutdown().await;
                    return Err(NetError::Rejected("client lacks the core data pack".into()));
                }
                for p in shared.registry_payloads.iter() {
                    conn.writer.queue(p);
                }
                conn.writer.queue(&cfg::FinishConfiguration {}.to_payload());
                conn.writer.flush().await?;
                registries_sent = true;
            }
            sb::FINISH_CONFIGURATION if registries_sent => return Ok(info),
            _ => tracing::trace!(id, "ignoring configuration packet"),
        }
    }
}

fn core_pack() -> KnownPack {
    KnownPack {
        namespace: "minecraft".into(),
        id: "core".into(),
        version: vanadite_data::GAME_VERSION.into(),
    }
}

async fn play(
    conn: Conn,
    shared: Arc<Shared>,
    profile: GameProfile,
    info: Option<ClientInformationData>,
) {
    let (mut reader, writer) = conn.into_split();
    let (sink, out_rx, queued) = PlayerSink::new();
    let (in_tx, in_rx) = mpsc::channel::<Inbound>(1024);
    let name = profile.name.clone();
    tokio::spawn(write_loop(writer, out_rx, queued));
    if shared
        .joins
        .send(NewPlayer {
            profile,
            info,
            sink,
            inbound: in_rx,
        })
        .is_err()
    {
        return;
    }
    let reason = read_loop(&mut reader, &in_tx).await;
    tracing::debug!(%name, "connection ended: {reason}");
    let _ = in_tx.send(Inbound::Closed(reason)).await;
}

async fn read_loop(reader: &mut ConnReader, tx: &mpsc::Sender<Inbound>) -> String {
    loop {
        let payload = tokio::select! {
            r = reader.recv() => match r {
                Ok(p) => p,
                Err(NetError::Closed) => return "disconnected".into(),
                Err(e) => return e.to_string(),
            },
            () = tx.closed() => return "removed by server".into(),
        };
        match decode_play(&payload) {
            Ok(Some(packet)) => {
                if tx.send(packet).await.is_err() {
                    return "removed by server".into();
                }
            }
            Ok(None) => {}
            Err(e) => return format!("bad packet: {e}"),
        }
    }
}

async fn write_loop(
    mut writer: ConnWriter,
    mut rx: mpsc::UnboundedReceiver<Outbound>,
    queued: Arc<std::sync::atomic::AtomicUsize>,
) {
    while let Some(first) = rx.recv().await {
        let mut next = Some(first);
        while let Some(msg) = next.take() {
            match msg {
                Outbound::Payload(p) => {
                    queued.fetch_sub(p.len(), Ordering::AcqRel);
                    writer.queue(&p);
                }
                Outbound::Disconnect(reason) => {
                    writer.queue(
                        &vanadite_packets::play::PlayDisconnect {
                            reason: reason.into(),
                        }
                        .to_payload(),
                    );
                    writer.shutdown().await;
                    return;
                }
            }
            if writer.pending() < 256 * 1024 {
                next = rx.try_recv().ok();
            }
        }
        if writer.flush().await.is_err() {
            return;
        }
    }
    writer.shutdown().await;
}
