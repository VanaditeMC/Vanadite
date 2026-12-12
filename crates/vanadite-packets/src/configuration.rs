//! Configuration state.

use vanadite_protocol::codec::{Decode, Encode, Reader};
use vanadite_protocol::types::RemainingBytes;
use vanadite_protocol::{Result, VarInt};

use crate::ids::configuration::{clientbound as cb, serverbound as sb};
use crate::{Nbt, packet};

/// Client settings, sent in configuration and again in play when they change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInformationData {
    pub locale: String,
    pub view_distance: i8,
    pub chat_mode: VarInt,
    pub chat_colors: bool,
    pub skin_parts: u8,
    pub main_hand: VarInt,
    pub text_filtering: bool,
    pub allow_server_listings: bool,
    pub particle_status: VarInt,
}

impl Encode for ClientInformationData {
    fn encode(&self, out: &mut Vec<u8>) {
        self.locale.encode(out);
        self.view_distance.encode(out);
        self.chat_mode.encode(out);
        self.chat_colors.encode(out);
        self.skin_parts.encode(out);
        self.main_hand.encode(out);
        self.text_filtering.encode(out);
        self.allow_server_listings.encode(out);
        self.particle_status.encode(out);
    }
}

impl Decode for ClientInformationData {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            locale: r.string(16)?,
            view_distance: i8::decode(r)?,
            chat_mode: VarInt::decode(r)?,
            chat_colors: bool::decode(r)?,
            skin_parts: u8::decode(r)?,
            main_hand: VarInt::decode(r)?,
            text_filtering: bool::decode(r)?,
            allow_server_listings: bool::decode(r)?,
            particle_status: VarInt::decode(r)?,
        })
    }
}

/// A data pack the client may already know, letting the server omit registry contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownPack {
    pub namespace: String,
    pub id: String,
    pub version: String,
}

impl Encode for KnownPack {
    fn encode(&self, out: &mut Vec<u8>) {
        self.namespace.encode(out);
        self.id.encode(out);
        self.version.encode(out);
    }
}

impl Decode for KnownPack {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            namespace: String::decode(r)?,
            id: String::decode(r)?,
            version: String::decode(r)?,
        })
    }
}

/// One registry entry; `data` is omitted when the client has it from a known pack.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryEntry {
    pub id: String,
    pub data: Option<Nbt>,
}

impl Encode for RegistryEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        self.data.encode(out);
    }
}

impl Decode for RegistryEntry {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            id: String::decode(r)?,
            data: Option::<Nbt>::decode(r)?,
        })
    }
}

/// Tags of one registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryTags {
    pub registry: String,
    pub tags: Vec<(String, Vec<VarInt>)>,
}

impl Encode for RegistryTags {
    fn encode(&self, out: &mut Vec<u8>) {
        self.registry.encode(out);
        self.tags.encode(out);
    }
}

impl Decode for RegistryTags {
    fn decode(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            registry: String::decode(r)?,
            tags: Vec::decode(r)?,
        })
    }
}

// Serverbound
packet!(ClientInformation = sb::CLIENT_INFORMATION; { info: ClientInformationData });
packet!(ServerboundCustomPayload = sb::CUSTOM_PAYLOAD; { channel: String, data: RemainingBytes });
packet!(FinishConfigurationAck = sb::FINISH_CONFIGURATION; {});
packet!(ServerboundKeepAlive = sb::KEEP_ALIVE; { id: i64 });
packet!(ServerboundSelectKnownPacks = sb::SELECT_KNOWN_PACKS; { packs: Vec<KnownPack> });

// Clientbound
packet!(ClientboundCustomPayload = cb::CUSTOM_PAYLOAD; { channel: String, data: RemainingBytes });
packet!(ConfigurationDisconnect = cb::DISCONNECT; { reason: Nbt });
packet!(FinishConfiguration = cb::FINISH_CONFIGURATION; {});
packet!(ClientboundKeepAlive = cb::KEEP_ALIVE; { id: i64 });
packet!(RegistryData = cb::REGISTRY_DATA; { registry: String, entries: Vec<RegistryEntry> });
packet!(UpdateEnabledFeatures = cb::UPDATE_ENABLED_FEATURES; { features: Vec<String> });
packet!(UpdateTags = cb::UPDATE_TAGS; { registries: Vec<RegistryTags> });
packet!(ClientboundSelectKnownPacks = cb::SELECT_KNOWN_PACKS; { packs: Vec<KnownPack> });

#[cfg(test)]
mod tests {
    use super::*;
    use vanadite_protocol::nbt::Text;

    #[test]
    fn round_trip() {
        crate::round_trip(&ClientInformation {
            info: ClientInformationData {
                locale: "de_de".into(),
                view_distance: 12,
                chat_mode: VarInt(0),
                chat_colors: true,
                skin_parts: 0x7f,
                main_hand: VarInt(1),
                text_filtering: false,
                allow_server_listings: true,
                particle_status: VarInt(0),
            },
        });
        crate::round_trip(&RegistryData {
            registry: "minecraft:dimension_type".into(),
            entries: vec![
                RegistryEntry {
                    id: "minecraft:overworld".into(),
                    data: None,
                },
                RegistryEntry {
                    id: "minecraft:x".into(),
                    data: Some(Nbt::from(Text::plain("raw"))),
                },
            ],
        });
        crate::round_trip(&UpdateTags {
            registries: vec![RegistryTags {
                registry: "minecraft:block".into(),
                tags: vec![("minecraft:logs".into(), vec![VarInt(1), VarInt(2)])],
            }],
        });
        crate::round_trip(&ClientboundSelectKnownPacks {
            packs: vec![KnownPack {
                namespace: "minecraft".into(),
                id: "core".into(),
                version: "26.4".into(),
            }],
        });
        crate::round_trip(&ConfigurationDisconnect {
            reason: Text::colored("bye", "red").into(),
        });
    }
}
