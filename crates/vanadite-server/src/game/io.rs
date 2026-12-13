//! Channels between connection tasks and the game thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::mpsc;
use vanadite_packets::configuration::ClientInformationData;
use vanadite_packets::play as p;
use vanadite_packets::{GameProfile, Packet, ids};
use vanadite_protocol::nbt::Text;
use vanadite_protocol::{Decode, ProtocolError, Reader};

/// Outbound bytes a client may have queued before it is disconnected as too slow.
pub const MAX_QUEUED_BYTES: usize = 64 << 20;

/// A decoded packet from a playing client.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    AcceptTeleport(i32),
    Move {
        pos: Option<(f64, f64, f64)>,
        rot: Option<(f32, f32)>,
        on_ground: bool,
    },
    Action(p::PlayerAction),
    UseItemOn(p::UseItemOn),
    CarriedItem(i16),
    CreativeSlot {
        slot: i16,
        item: p::ItemStack,
    },
    ChunkBatchReceived(f32),
    KeepAlive(i64),
    Chat(String),
    Command(String),
    ClientInformation(ClientInformationData),
    /// A `ServerboundPlayerCommand` action (sprinting, elytra start, ...).
    PlayerCommand(i32),
    /// Movement key flags.
    Input(u8),
    /// The player started (true) or stopped flying.
    Flying(bool),
    /// Main-hand arm swing.
    Punch,
    /// Use of the item in a hand (0 main, 1 off) without a target block.
    UseItem(p::UseItem),
    PlaceRecipe(p::PlaceRecipe),
    /// F3+F4 game mode switcher; carries the game mode id.
    ChangeGameMode(i32),
    /// A click in a container window.
    Click(p::ContainerClick),
    /// The player closed a container window.
    CloseContainer(i32),
    /// Attack on the entity with this id.
    Attack(i32),
    Interact(p::Interact),
    /// Client command (respawn).
    ClientCommand(i32),
    Loaded,
    /// The connection ended; carries a reason for the log.
    Closed(String),
}

/// Decodes the play packets Vanadite acts on; other packets are ignored (`Ok(None)`).
pub fn decode_play(payload: &[u8]) -> Result<Option<Inbound>, ProtocolError> {
    use ids::play::serverbound as sb;
    let mut r = Reader::new(payload);
    let id = r.var_int()?;
    let body = r.take_rest();
    let flags_on_ground = |f: u8| f & p::move_flags::ON_GROUND != 0;
    Ok(Some(match id {
        sb::ACCEPT_TELEPORTATION => {
            Inbound::AcceptTeleport(p::AcceptTeleportation::from_body(body)?.teleport_id.0)
        }
        sb::MOVE_PLAYER_POS => {
            let m = p::MovePlayerPos::from_body(body)?;
            Inbound::Move {
                pos: Some((m.x, m.y, m.z)),
                rot: None,
                on_ground: flags_on_ground(m.flags),
            }
        }
        sb::MOVE_PLAYER_POS_ROT => {
            let m = p::MovePlayerPosRot::from_body(body)?;
            Inbound::Move {
                pos: Some((m.x, m.y, m.z)),
                rot: Some((m.yaw, m.pitch)),
                on_ground: flags_on_ground(m.flags),
            }
        }
        sb::MOVE_PLAYER_ROT => {
            let m = p::MovePlayerRot::from_body(body)?;
            Inbound::Move {
                pos: None,
                rot: Some((m.yaw, m.pitch)),
                on_ground: flags_on_ground(m.flags),
            }
        }
        sb::MOVE_PLAYER_STATUS_ONLY => {
            let m = p::MovePlayerStatusOnly::from_body(body)?;
            Inbound::Move {
                pos: None,
                rot: None,
                on_ground: flags_on_ground(m.flags),
            }
        }
        sb::PLAYER_ACTION => Inbound::Action(p::PlayerAction::from_body(body)?),
        sb::USE_ITEM_ON => Inbound::UseItemOn(p::UseItemOn::from_body(body)?),
        sb::SET_CARRIED_ITEM => Inbound::CarriedItem(p::SetCarriedItem::from_body(body)?.slot),
        sb::SET_CREATIVE_MODE_SLOT => {
            let s = p::SetCreativeModeSlot::from_body(body)?;
            Inbound::CreativeSlot {
                slot: s.slot,
                item: match p::ItemStack::decode(&mut Reader::new(&s.item.0)) {
                    Ok(stack) => stack,
                    Err(_) => {
                        // Creative mode also sends components we do not support yet.
                        let Some((count, item)) = s.item_id()? else {
                            return Ok(None);
                        };
                        p::ItemStack {
                            count,
                            item,
                            ..p::ItemStack::EMPTY
                        }
                    }
                },
            }
        }
        sb::CHUNK_BATCH_RECEIVED => {
            Inbound::ChunkBatchReceived(p::ChunkBatchReceived::from_body(body)?.chunks_per_tick)
        }
        sb::KEEP_ALIVE => Inbound::KeepAlive(p::ServerboundKeepAlive::from_body(body)?.id),
        sb::CHAT => {
            let mut r = Reader::new(body);
            Inbound::Chat(r.string(256)?)
        }
        sb::CHAT_COMMAND => {
            let mut r = Reader::new(body);
            Inbound::Command(r.string(32767)?)
        }
        sb::CLIENT_INFORMATION => {
            Inbound::ClientInformation(p::PlayClientInformation::from_body(body)?.info)
        }
        sb::PLAYER_COMMAND => Inbound::PlayerCommand(p::PlayerCommand::from_body(body)?.action.0),
        sb::PLAYER_INPUT => Inbound::Input(p::PlayerInput::from_body(body)?.flags),
        sb::PLAYER_ABILITIES => Inbound::Flying(
            p::ServerboundPlayerAbilities::from_body(body)?.flags & p::abilities::FLYING != 0,
        ),
        sb::PUNCH => Inbound::Punch,
        sb::USE_ITEM => Inbound::UseItem(p::UseItem::from_body(body)?),
        sb::PLACE_RECIPE => Inbound::PlaceRecipe(p::PlaceRecipe::from_body(body)?),
        sb::CHANGE_GAME_MODE => Inbound::ChangeGameMode(p::ChangeGameMode::from_body(body)?.mode.0),
        sb::PLAYER_LOADED => Inbound::Loaded,
        sb::INTERACT => Inbound::Interact(p::Interact::from_body(body)?),
        sb::ATTACK => Inbound::Attack(p::Attack::from_body(body)?.entity_id.0),
        sb::CLIENT_COMMAND => Inbound::ClientCommand(p::ClientCommand::from_body(body)?.action.0),
        sb::CONTAINER_CLICK => Inbound::Click(p::ContainerClick::from_body(body)?),
        sb::CONTAINER_CLOSE => Inbound::CloseContainer(
            p::ServerboundContainerClose::from_body(body)?
                .container_id
                .0,
        ),
        _ => return Ok(None),
    }))
}

/// Something to send to a client.
#[derive(Debug)]
pub enum Outbound {
    /// A packet payload (id + body).
    Payload(Vec<u8>),
    /// Send a disconnect packet and close the connection.
    Disconnect(Text),
}

/// Sending side for one player, with a bound on queued bytes.
#[derive(Debug, Clone)]
pub struct PlayerSink {
    tx: mpsc::UnboundedSender<Outbound>,
    queued: Arc<AtomicUsize>,
}

impl PlayerSink {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<Outbound>, Arc<AtomicUsize>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let queued = Arc::new(AtomicUsize::new(0));
        (
            Self {
                tx,
                queued: queued.clone(),
            },
            rx,
            queued,
        )
    }

    /// Queues a payload; returns false if the client is gone or too far behind.
    pub fn send_payload(&self, payload: Vec<u8>) -> bool {
        let len = payload.len();
        if self.queued.fetch_add(len, Ordering::AcqRel) + len > MAX_QUEUED_BYTES {
            return false;
        }
        self.tx.send(Outbound::Payload(payload)).is_ok()
    }

    pub fn send<P: Packet>(&self, packet: &P) -> bool {
        self.send_payload(packet.to_payload())
    }

    pub fn disconnect(&self, reason: Text) {
        let _ = self.tx.send(Outbound::Disconnect(reason));
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// A player that finished configuration and is handed to the game.
#[derive(Debug)]
pub struct NewPlayer {
    pub profile: GameProfile,
    /// The player's IP address (forwarded by the proxy when there is one).
    pub address: String,
    pub info: Option<ClientInformationData>,
    pub sink: PlayerSink,
    pub inbound: mpsc::Receiver<Inbound>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_protocol::VarInt;

    #[test]
    fn decodes_movement_and_ignores_unknown() {
        let m = p::MovePlayerPosRot {
            x: 1.0,
            y: 2.0,
            z: 3.0,
            yaw: 4.0,
            pitch: 5.0,
            flags: 1,
        };
        assert_eq!(
            decode_play(&m.to_payload()).expect("ok"),
            Some(Inbound::Move {
                pos: Some((1.0, 2.0, 3.0)),
                rot: Some((4.0, 5.0)),
                on_ground: true
            })
        );
        let mut unknown = Vec::new();
        vanadite_protocol::codec::write_var_int(&mut unknown, 0x7f);
        assert_eq!(decode_play(&unknown).expect("ok"), None);
        let t = p::AcceptTeleportation {
            teleport_id: VarInt(3),
            x: 0.0,
            y: 0.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
        };
        assert_eq!(
            decode_play(&t.to_payload()).expect("ok"),
            Some(Inbound::AcceptTeleport(3))
        );
    }

    #[test]
    fn malformed_packets_are_errors() {
        let mut bad = Vec::new();
        vanadite_protocol::codec::write_var_int(&mut bad, ids::play::serverbound::MOVE_PLAYER_POS);
        bad.extend_from_slice(&[1, 2, 3]);
        assert!(decode_play(&bad).is_err());
    }

    #[test]
    fn sink_bounds_queued_bytes() {
        let (sink, _rx, queued) = PlayerSink::new();
        assert!(sink.send_payload(vec![0; 1024]));
        assert_eq!(queued.load(Ordering::Acquire), 1024);
        assert!(!sink.send_payload(vec![0; MAX_QUEUED_BYTES]));
    }
}
