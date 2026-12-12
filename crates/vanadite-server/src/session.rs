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
use vanadite_protocol::types::{ByteArray, RemainingBytes};
use vanadite_protocol::{ProtocolError, VarInt};

use crate::auth;
use crate::game::io::{Inbound, NewPlayer, Outbound, PlayerSink, decode_play};
use crate::key_exchange::{self, ServerExchange};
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
        Ok(Some((profile, ip, info))) => play(conn, shared, profile, ip, info).await,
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
) -> Result<Option<(GameProfile, String, Option<ClientInformationData>)>, NetError> {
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
            let Some((profile, ip)) = login(conn, shared, peer).await? else {
                return Ok(None);
            };
            let info = configure(conn, shared).await?;
            Ok(Some((profile, ip, info)))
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
) -> Result<Option<(GameProfile, String)>, NetError> {
    let hello: login::Hello = expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "login")?;
    if !auth::valid_name(&hello.name) {
        disconnect_login(conn, "Invalid username").await;
        return Ok(None);
    }
    if shared.is_stopping() {
        disconnect_login(conn, "Server is shutting down").await;
        return Ok(None);
    }

    let proxy = &shared.config.proxy;
    let mut forwarded_ip = None;
    let profile = if let Some(request) = crate::forwarding::request(proxy.mode) {
        conn.send(&login::CustomQuery {
            transaction_id: VarInt(1),
            channel: request.channel.to_string(),
            data: RemainingBytes(request.payload.clone()),
        })
        .await?;
        let answer: login::CustomQueryAnswer =
            expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "login")?;
        let data = answer
            .data
            .as_ref()
            .filter(|_| answer.transaction_id.0 == 1)
            .map(|d| d.0.as_slice());
        match request.verify(&proxy.effective_secret(), data) {
            Ok(f) => {
                tracing::info!(name = %f.profile.name, %peer, address = %f.address, "accepted forwarded player");
                forwarded_ip = Some(f.address);
                f.profile
            }
            Err(e) => {
                tracing::warn!(name = %hello.name, %peer, "login rejected: {e}");
                let message = match e {
                    crate::forwarding::ForwardingError::NotForwarded => {
                        "This server only accepts connections through its proxy."
                    }
                    _ => "Unable to verify player details.",
                };
                disconnect_login(conn, message).await;
                return Ok(None);
            }
        }
    } else if shared.config.server.online_mode {
        let exchange = ServerExchange::new(vanadite_data::PROTOCOL_VERSION)
            .map_err(|e| NetError::Rejected(e.to_string()))?;
        conn.send(&login::KeyRequest {
            salt: exchange.salt(),
            server_id: key_exchange::SERVER_NAME.to_string(),
            public_key: ByteArray(exchange.public_key().to_vec()),
            should_authenticate: true,
        })
        .await?;
        let resp: login::KeyResponse = expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "login")?;
        let keys = exchange
            .finish(&hello.name, &resp.public_key.0, &resp.signature)
            .map_err(|e| NetError::Rejected(e.to_string()))?;
        let name = hello.name.clone();
        let server_id = keys.auth_digest.clone();
        let result = tokio::task::spawn_blocking(move || auth::has_joined(&name, &server_id))
            .await
            .map_err(|e| NetError::Rejected(e.to_string()))?;
        let profile = match result {
            Ok(p) => p,
            Err(e) => {
                // Like vanilla, a failed check is reported before encryption is switched on.
                tracing::info!(name = %hello.name, %peer, "login rejected: {e}");
                disconnect_login(conn, &e.to_string()).await;
                return Ok(None);
            }
        };
        // 26.4: the switch to encryption is negotiated with ApplyOptions / OptionsApplied.
        conn.send(&login::ApplyOptions {
            options: options::ENCRYPTION,
        })
        .await?;
        let _: login::OptionsApplied = expect(&conn.recv_timeout(LOGIN_TIMEOUT).await?, "login")?;
        conn.enable_encryption(&keys);
        profile
    } else {
        GameProfile {
            id: auth::offline_uuid(&hello.name),
            name: hello.name.clone(),
            properties: Vec::new(),
        }
    };

    let ip = forwarded_ip.unwrap_or_else(|| {
        peer.parse::<std::net::SocketAddr>()
            .map_or_else(|_| peer.to_string(), |a| a.ip().to_string())
    });
    let denial = shared.access.read().login_denial(profile.id, &ip);
    if let Some(message) = denial {
        tracing::info!(name = %profile.name, %ip, "login denied: {}", message.replace('\n', " "));
        disconnect_login(conn, &message).await;
        return Ok(None);
    }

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
    Ok(Some((profile, ip)))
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
    address: String,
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
            address,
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
