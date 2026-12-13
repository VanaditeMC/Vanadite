//! A minimal simulated Minecraft client for integration and load tests.
//!
//! It speaks the same wire protocol as the vanilla client for the parts it implements (offline
//! login, configuration, joining, chunk batches, keep-alive, movement and block interaction).
//! It shares packet definitions with the server, so it cannot detect layout mistakes made
//! identically on both sides; compatibility with the real client is tested separately.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use vanadite_packets::configuration::{self as cfg, ClientInformationData};
use vanadite_packets::handshake::{Intention, intent};
use vanadite_packets::play as p;
use vanadite_packets::{Packet, ids, login, split_payload, status};
use vanadite_protocol::frame::{CompressionSettings, FrameDecoder, write_frame};
use vanadite_protocol::{Position, Uuid, VarInt};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// A raw packet: id and body.
#[derive(Debug, Clone)]
pub struct Raw {
    pub id: i32,
    pub body: Vec<u8>,
}

/// A container window as last sent: (container id, slots as (item, count), carried item).
pub type Window = (i32, Vec<(i32, i32)>, (i32, i32));

/// One simulated connection.
#[derive(Debug)]
pub struct TestClient {
    stream: TcpStream,
    decoder: FrameDecoder,
    compression: Option<CompressionSettings>,
    buf: Vec<u8>,
    pub name: String,
    pub entity_id: i32,
    pub position: (f64, f64, f64),
    pub chunks: HashSet<(i32, i32)>,
    /// Raw section data of received chunks.
    pub chunk_data: HashMap<(i32, i32), Vec<u8>>,
    pub teleports: u32,
    pub messages: Vec<String>,
    pub block_updates: Vec<(Position, i32)>,
    /// Spawned entities by id: position.
    pub entities: HashMap<i32, (f64, f64, f64)>,
    /// Last shared entity flags received per entity id.
    pub entity_flags: HashMap<i32, u8>,
    /// Operator level announced for this player.
    pub op_level: Option<u8>,
    /// Number of command trees received.
    pub command_trees: u32,
    /// How often the server restarted the configuration phase (for example a proxy switching servers).
    pub reconfigurations: u32,
    /// Inventory slots set by the server: (item id, count).
    pub inventory: HashMap<i32, (i32, i32)>,
    /// Last game mode set by the server.
    pub game_mode: Option<u8>,
    /// Highest block change sequence the server acknowledged.
    pub acked_sequence: i32,
    /// Last full window content: (container id, slots as (item, count), carried item).
    pub window: Option<Window>,
    /// Windows the server opened: (container id, menu type).
    pub opened: Vec<(i32, i32)>,
}

impl TestClient {
    async fn connect(addr: &str) -> anyhow::Result<Self> {
        let stream = TcpStream::connect(addr)
            .await
            .with_context(|| format!("connect to {addr}"))?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            decoder: FrameDecoder::new(),
            compression: None,
            buf: vec![0; 64 * 1024],
            name: String::new(),
            entity_id: 0,
            position: (0.0, 0.0, 0.0),
            chunks: HashSet::new(),
            chunk_data: HashMap::new(),
            teleports: 0,
            messages: Vec::new(),
            block_updates: Vec::new(),
            entities: HashMap::new(),
            entity_flags: HashMap::new(),
            op_level: None,
            command_trees: 0,
            reconfigurations: 0,
            acked_sequence: 0,
            window: None,
            opened: Vec::new(),
            inventory: HashMap::new(),
            game_mode: None,
        })
    }

    pub async fn send<P: Packet>(&mut self, packet: &P) -> anyhow::Result<()> {
        let mut out = Vec::new();
        write_frame(&mut out, &packet.to_payload(), self.compression);
        self.stream.write_all(&out).await?;
        Ok(())
    }

    async fn send_raw_frame(&mut self, frame_content: &[u8]) -> anyhow::Result<()> {
        let mut out = Vec::new();
        vanadite_protocol::codec::write_var_int(&mut out, frame_content.len() as i32);
        out.extend_from_slice(frame_content);
        self.stream.write_all(&out).await?;
        Ok(())
    }

    /// Next packet, with a timeout.
    pub async fn recv(&mut self) -> anyhow::Result<Raw> {
        tokio::time::timeout(DEFAULT_TIMEOUT, async {
            loop {
                if let Some(payload) = self.decoder.next_packet()? {
                    let (id, body) = split_payload(&payload)?;
                    return Ok(Raw {
                        id,
                        body: body.to_vec(),
                    });
                }
                let n = self.stream.read(&mut self.buf).await?;
                if n == 0 {
                    bail!("server closed the connection");
                }
                self.decoder.push(&self.buf[..n]);
            }
        })
        .await
        .context("timed out waiting for a packet")?
    }

    /// Queries the server list status.
    pub async fn status(addr: &str) -> anyhow::Result<serde_json::Value> {
        let mut c = Self::connect(addr).await?;
        c.send(&handshake(addr, intent::STATUS)).await?;
        c.send(&status::StatusRequest {}).await?;
        let r = c.recv().await?;
        let resp = status::StatusResponse::from_body(&r.body)?;
        c.send(&status::PingRequest { time: 42 }).await?;
        let pong = status::PongResponse::from_body(&c.recv().await?.body)?;
        if pong.time != 42 {
            bail!("pong mismatch");
        }
        Ok(serde_json::from_str(&resp.json)?)
    }

    /// Logs in (offline mode) and completes configuration. Returns after the play `login`
    /// packet was received.
    pub async fn join(addr: &str, name: &str) -> anyhow::Result<Self> {
        Self::join_with(addr, name, |_, _| None).await
    }

    /// Like [`Self::join`], answering login plugin requests (channel, payload) with `answer`;
    /// `None` is the answer of a client that does not understand the request.
    pub async fn join_with(
        addr: &str,
        name: &str,
        mut answer: impl FnMut(&str, &[u8]) -> Option<Vec<u8>>,
    ) -> anyhow::Result<Self> {
        let mut c = Self::connect(addr).await?;
        c.name = name.to_string();
        c.send(&handshake(addr, intent::LOGIN)).await?;
        c.send(&login::Hello {
            name: name.into(),
            profile_id: Uuid::NIL,
        })
        .await?;
        let mut compression_threshold = None;
        loop {
            let r = c.recv().await?;
            match r.id {
                ids::login::clientbound::SETUP_COMPRESSION => {
                    compression_threshold =
                        Some(login::SetupCompression::from_body(&r.body)?.threshold.0 as usize);
                }
                ids::login::clientbound::LOGIN_FINISHED => {
                    let finished = login::LoginFinished::from_body(&r.body)?;
                    if finished.profile.name != name {
                        bail!("profile name mismatch");
                    }
                    // Acknowledge in uncompressed framing, then switch.
                    c.send_raw_frame(&[ids::login::serverbound::LOGIN_ACKNOWLEDGED as u8])
                        .await?;
                    if finished.options & login::options::COMPRESSION != 0 {
                        let threshold =
                            compression_threshold.context("compression flag without threshold")?;
                        c.decoder.enable_compression(threshold);
                        c.compression = Some(CompressionSettings {
                            threshold,
                            level: 1,
                        });
                    }
                    break;
                }
                ids::login::clientbound::LOGIN_DISCONNECT => {
                    bail!(
                        "login rejected: {}",
                        login::LoginDisconnect::from_body(&r.body)?.reason_json
                    )
                }
                ids::login::clientbound::CUSTOM_QUERY => {
                    let q = login::CustomQuery::from_body(&r.body)?;
                    let data =
                        answer(&q.channel, &q.data.0).map(vanadite_protocol::types::RemainingBytes);
                    c.send(&login::CustomQueryAnswer {
                        transaction_id: q.transaction_id,
                        data,
                    })
                    .await?;
                }
                ids::login::clientbound::KEY => bail!("server is in online mode"),
                other => bail!("unexpected login packet {other}"),
            }
        }
        c.configure().await?;
        Ok(c)
    }

    /// Runs the configuration phase until the play `login` packet, as after login or when the
    /// server (or a proxy switching servers) restarts configuration.
    async fn configure(&mut self) -> anyhow::Result<()> {
        let c = self;
        c.send(&cfg::ClientInformation {
            info: ClientInformationData {
                locale: "en_us".into(),
                view_distance: 4,
                chat_mode: VarInt(0),
                chat_colors: true,
                skin_parts: 0x7f,
                main_hand: VarInt(1),
                text_filtering: false,
                allow_server_listings: true,
                particle_status: VarInt(0),
            },
        })
        .await?;
        loop {
            let r = c.recv().await?;
            match r.id {
                ids::configuration::clientbound::SELECT_KNOWN_PACKS => {
                    let packs = cfg::ClientboundSelectKnownPacks::from_body(&r.body)?.packs;
                    c.send(&cfg::ServerboundSelectKnownPacks { packs }).await?;
                }
                ids::configuration::clientbound::REGISTRY_DATA => {
                    cfg::RegistryData::from_body(&r.body)?;
                }
                ids::configuration::clientbound::UPDATE_TAGS => {
                    cfg::UpdateTags::from_body(&r.body)?;
                }
                ids::configuration::clientbound::FINISH_CONFIGURATION => {
                    c.send(&cfg::FinishConfigurationAck {}).await?;
                    break;
                }
                ids::configuration::clientbound::DISCONNECT => {
                    bail!("disconnected during configuration")
                }
                _ => {}
            }
        }
        let r = c.recv().await?;
        if r.id != ids::play::clientbound::LOGIN {
            bail!("expected play login, got packet {}", r.id);
        }
        let login = p::Login::from_body(&r.body)?;
        c.entity_id = login.entity_id;
        Ok(())
    }

    /// Handles one play packet like a client would (keep-alive, teleports, chunk batches).
    pub async fn process(&mut self) -> anyhow::Result<Raw> {
        use ids::play::clientbound as cb;
        let r = self.recv().await?;
        match r.id {
            cb::KEEP_ALIVE => {
                let ka = p::ClientboundKeepAlive::from_body(&r.body)?;
                self.send(&p::ServerboundKeepAlive { id: ka.id }).await?;
            }
            cb::PLAYER_POSITION => {
                let pos = p::PlayerPosition::from_body(&r.body)?;
                self.position = (pos.x, pos.y, pos.z);
                self.teleports += 1;
                self.send(&p::AcceptTeleportation {
                    teleport_id: pos.teleport_id,
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    yaw: pos.yaw,
                    pitch: pos.pitch,
                })
                .await?;
            }
            cb::LEVEL_CHUNK_WITH_LIGHT => {
                let chunk = p::LevelChunkWithLight::from_body(&r.body)?;
                // The outer byte array can decode even when a section is truncated.
                validate_overworld_sections(&chunk.data.0).with_context(|| {
                    format!("invalid sections in chunk {}, {}", chunk.x, chunk.z)
                })?;
                self.chunks.insert((chunk.x, chunk.z));
                self.chunk_data.insert((chunk.x, chunk.z), chunk.data.0);
            }
            cb::FORGET_LEVEL_CHUNK => {
                let f = p::ForgetLevelChunk::from_body(&r.body)?;
                self.chunks.remove(&(f.x, f.z));
                self.chunk_data.remove(&(f.x, f.z));
            }
            cb::CHUNK_BATCH_FINISHED => {
                self.send(&p::ChunkBatchReceived {
                    chunks_per_tick: 25.0,
                })
                .await?;
            }
            cb::SYSTEM_CHAT => {
                let mut reader = vanadite_protocol::Reader::new(&r.body);
                vanadite_protocol::nbt::skip_network(&mut reader)?;
                self.messages
                    .push(String::from_utf8_lossy(&r.body).into_owned());
            }
            cb::BLOCK_UPDATE => {
                let u = p::BlockUpdate::from_body(&r.body)?;
                self.block_updates.push((u.pos, u.state.0));
            }
            cb::ADD_ENTITY => {
                let a = p::AddEntity::from_body(&r.body)?;
                self.entities.insert(a.entity_id.0, (a.x, a.y, a.z));
            }
            cb::ENTITY_POSITION_SYNC => {
                let s = p::EntityPositionSync::from_body(&r.body)?;
                if let Some(pos) = self.entities.get_mut(&s.entity_id.0) {
                    *pos = (s.x, s.y, s.z);
                }
            }
            cb::REMOVE_ENTITIES => {
                for id in p::RemoveEntities::from_body(&r.body)?.entity_ids {
                    self.entities.remove(&id.0);
                }
            }
            cb::SET_ENTITY_DATA => {
                let d = p::SetEntityData::from_body(&r.body)?;
                // Entries are (index, serializer, value); shared flags are index 0, a byte.
                if let [0, 0, flags, ..] = d.data.0[..] {
                    self.entity_flags.insert(d.entity_id.0, flags);
                }
            }
            cb::ENTITY_EVENT => {
                let e = p::EntityEvent::from_body(&r.body)?;
                if e.entity_id == self.entity_id
                    && (p::entity_event::PERMISSION_LEVEL_ALL
                        ..=p::entity_event::PERMISSION_LEVEL_ALL + 4)
                        .contains(&e.event)
                {
                    self.op_level = Some(e.event - p::entity_event::PERMISSION_LEVEL_ALL);
                }
            }
            cb::COMMANDS => self.command_trees += 1,
            cb::CONTAINER_SET_CONTENT => {
                let c = p::ContainerSetContent::from_body(&r.body)?;
                self.window = Some((
                    c.container_id.0,
                    c.items.iter().map(|s| (s.item, s.count)).collect(),
                    (c.carried.item, c.carried.count),
                ));
            }
            cb::OPEN_SCREEN => {
                let o = p::OpenScreen::from_body(&r.body)?;
                self.opened.push((o.container_id.0, o.menu_type.0));
            }
            cb::BLOCK_CHANGED_ACK => {
                let ack = p::BlockChangedAck::from_body(&r.body)?;
                self.acked_sequence = self.acked_sequence.max(ack.sequence.0);
            }
            cb::SET_PLAYER_INVENTORY => {
                let s = p::SetPlayerInventory::from_body(&r.body)?;
                if s.item.count > 0 {
                    self.inventory.insert(s.slot.0, (s.item.item, s.item.count));
                } else {
                    self.inventory.remove(&s.slot.0);
                }
            }
            cb::GAME_EVENT => {
                let g = p::GameEvent::from_body(&r.body)?;
                if g.event == p::game_event::CHANGE_GAME_MODE {
                    self.game_mode = Some(g.value as u8);
                }
            }
            cb::START_CONFIGURATION => {
                let mut out = Vec::new();
                let mut payload = Vec::new();
                vanadite_protocol::codec::write_var_int(
                    &mut payload,
                    ids::play::serverbound::CONFIGURATION_ACKNOWLEDGED,
                );
                write_frame(&mut out, &payload, self.compression);
                self.stream.write_all(&out).await?;
                self.chunks.clear();
                self.configure().await?;
                self.reconfigurations += 1;
            }
            cb::DISCONNECT => bail!("disconnected by server"),
            _ => {}
        }
        Ok(r)
    }

    /// Processes packets until `done` returns true.
    pub async fn process_until(
        &mut self,
        mut done: impl FnMut(&Self, &Raw) -> bool,
    ) -> anyhow::Result<()> {
        loop {
            let r = self.process().await?;
            if done(self, &r) {
                return Ok(());
            }
        }
    }

    /// Waits until the teleport arrived and all chunks within `radius` of it were received.
    pub async fn wait_for_spawn(&mut self, radius: i32) -> anyhow::Result<()> {
        self.process_until(|c, _| {
            if c.teleports == 0 {
                return false;
            }
            let cx = (c.position.0.floor() as i32) >> 4;
            let cz = (c.position.2.floor() as i32) >> 4;
            (-radius..=radius)
                .all(|x| (-radius..=radius).all(|z| c.chunks.contains(&(cx + x, cz + z))))
        })
        .await?;
        self.send(&p::PlayerLoaded {}).await
    }

    pub async fn move_to(&mut self, x: f64, y: f64, z: f64) -> anyhow::Result<()> {
        self.position = (x, y, z);
        self.send(&p::MovePlayerPos {
            x,
            y,
            z,
            flags: p::move_flags::ON_GROUND,
        })
        .await
    }

    pub async fn chat(&mut self, message: &str) -> anyhow::Result<()> {
        // Unsigned chat: message, timestamp, salt, no signature, empty last-seen update.
        let mut body = Vec::new();
        vanadite_protocol::codec::write_string(&mut body, message);
        body.extend_from_slice(&0i64.to_be_bytes());
        body.extend_from_slice(&0i64.to_be_bytes());
        body.push(0);
        body.push(0);
        body.extend_from_slice(&[0, 0, 0]);
        body.push(0);
        let mut payload = Vec::new();
        vanadite_protocol::codec::write_var_int(&mut payload, ids::play::serverbound::CHAT);
        payload.extend_from_slice(&body);
        let mut out = Vec::new();
        write_frame(&mut out, &payload, self.compression);
        self.stream.write_all(&out).await?;
        Ok(())
    }

    pub async fn command(&mut self, command: &str) -> anyhow::Result<()> {
        self.send(&p::ChatCommand {
            command: command.into(),
        })
        .await
    }
}

fn handshake(addr: &str, intent: i32) -> Intention {
    let (host, port) = addr.rsplit_once(':').unwrap_or((addr, "25565"));
    Intention {
        protocol_version: VarInt(vanadite_data::PROTOCOL_VERSION),
        host: host.to_string(),
        port: port.parse().unwrap_or(25565),
        intent: VarInt(intent),
    }
}

impl TestClient {
    /// Block state id at a position, decoded from received chunk data with an implementation
    /// independent of the server's encoder. `min_y` is the dimension's lowest block.
    pub fn block_state(&self, x: i32, y: i32, z: i32, min_y: i32) -> anyhow::Result<u32> {
        self.section_value(x, y, z, min_y, false)
    }

    pub fn biome(&self, x: i32, y: i32, z: i32, min_y: i32) -> anyhow::Result<u32> {
        self.section_value(x, y, z, min_y, true)
    }

    fn section_value(
        &self,
        x: i32,
        y: i32,
        z: i32,
        min_y: i32,
        biome: bool,
    ) -> anyhow::Result<u32> {
        let data = self
            .chunk_data
            .get(&(x >> 4, z >> 4))
            .context("chunk not received")?;
        let target = ((y - min_y) >> 4) as usize;
        let mut r = vanadite_protocol::Reader::new(data);
        let idx = ((((y - min_y) & 15) << 8) | ((z & 15) << 4) | (x & 15)) as usize;
        for section in 0..=target {
            r.take(4)?;
            let blocks =
                read_container(&mut r, false, (section == target && !biome).then_some(idx))?;
            let biomes = read_container(&mut r, true, (section == target && biome).then_some(idx))?;
            if let Some(value) = blocks.or(biomes) {
                return Ok(value);
            }
        }
        bail!("missing section")
    }
}

fn validate_overworld_sections(data: &[u8]) -> anyhow::Result<()> {
    let dimension =
        vanadite_data::dimension_type("minecraft:overworld").context("missing overworld")?;
    let mut r = vanadite_protocol::Reader::new(data);
    for section in 0..dimension.height / 16 {
        r.take(4)?;
        read_container(&mut r, false, None).with_context(|| format!("section {section} blocks"))?;
        read_container(&mut r, true, None).with_context(|| format!("section {section} biomes"))?;
    }
    anyhow::ensure!(r.remaining() == 0, "trailing chunk section data");
    Ok(())
}

/// The 26.4 chunk stream contains two block-resolution containers per section.
/// Validate the full span even when the caller only wants one cell.
fn read_container(
    r: &mut vanadite_protocol::Reader<'_>,
    biome: bool,
    index: Option<usize>,
) -> anyhow::Result<Option<u32>> {
    let bits = r.u8()?;
    if bits == 0 {
        let v = r.var_int()?;
        anyhow::ensure!(v >= 0, "negative registry id");
        return Ok(index.map(|_| v as u32));
    }
    let mut palette = [0; 256];
    let len = if bits <= 8 {
        anyhow::ensure!(biome || bits >= 4, "undersized block palette");
        let n = usize::try_from(r.var_int()?)?;
        anyhow::ensure!((1..=1 << bits).contains(&n), "invalid palette length");
        for v in &mut palette[..n] {
            *v = u32::try_from(r.var_int()?)?;
        }
        n
    } else {
        let states = vanadite_data::BlockState::count();
        anyhow::ensure!(
            !biome && u32::from(bits) == (states - 1).ilog2() + 1,
            "invalid direct width"
        );
        0
    };
    let per = 64 / usize::from(bits);
    let data = r.take(4096usize.div_ceil(per) * 8)?;
    let Some(i) = index else { return Ok(None) };
    let start = i / per * 8;
    let word = u64::from_be_bytes(data[start..start + 8].try_into()?);
    let value = ((word >> ((i % per) * usize::from(bits))) & ((1u64 << bits) - 1)) as usize;
    Ok(Some(if len == 0 {
        value as u32
    } else {
        *palette[..len]
            .get(value)
            .context("palette index out of range")?
    }))
}

impl TestClient {
    /// Clicks a slot of a container window (vanilla `ContainerInput` mode and button).
    pub async fn click(
        &mut self,
        container: i32,
        slot: i16,
        button: u8,
        mode: i32,
    ) -> anyhow::Result<()> {
        self.send(&p::ContainerClick {
            container_id: VarInt(container),
            state_id: VarInt(0),
            slot,
            button,
            mode: VarInt(mode),
            // No predicted changes, empty carried stack.
            predicted: vanadite_protocol::types::RemainingBytes(vec![0, 0]),
        })
        .await?;
        // Every click is answered with the full window.
        self.window = None;
        self.process_until(|c, _| c.window.is_some()).await?;
        Ok(())
    }

    /// Slot content of the last window update (0 count means empty).
    pub fn slot(&self, slot: usize) -> (i32, i32) {
        self.window
            .as_ref()
            .and_then(|(_, items, _)| items.get(slot).copied())
            .unwrap_or((0, 0))
    }
}

#[cfg(test)]
mod section_tests {
    use super::*;
    #[test]
    fn rejects_noise_sized_biomes_in_a_level_chunk() {
        let mut bytes = vec![0; 6];
        bytes.extend([1, 2, 42, 43]);
        bytes.extend([0; 8]);
        bytes.extend([0; 23 * 8]);
        assert!(validate_overworld_sections(&bytes).is_err());
        bytes.splice(18..18, [0; 63 * 8]);
        validate_overworld_sections(&bytes).expect("full biome array");
        bytes.push(0);
        assert!(validate_overworld_sections(&bytes).is_err());
    }
}
