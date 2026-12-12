//! The command tree sent to clients: it drives client-side parsing, syntax highlighting and tab
//! completion. Argument encodings were checked against the official 26.4 serializers.

use vanadite_packets::play::{self as p, CommandNode, command_flags as f};
use vanadite_protocol::codec::write_var_int;

/// Argument types Vanadite uses, with their properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    /// Entity selector or player name; `single` allows one target, `players` only players.
    Entity {
        single: bool,
        players: bool,
    },
    Integer {
        min: Option<i32>,
        max: Option<i32>,
    },
    /// One word without spaces.
    Word,
    /// The rest of the line.
    Greedy,
    /// A player name or selector resolved to profiles (also offline players).
    GameProfile,
    GameMode,
    /// Three coordinates, absolute, relative (`~`) or local (`^`).
    Vec3,
    /// An item id (with optional components).
    Item,
    /// Chat text with selectors.
    Message,
    /// A duration in ticks, seconds (`s`) or days (`d`), at least `min` ticks.
    Time {
        min: i32,
    },
}

impl Arg {
    fn type_name(self) -> &'static str {
        match self {
            Arg::Entity { .. } => "minecraft:entity",
            Arg::Integer { .. } => "minecraft:integer",
            Arg::Word => "minecraft:word",
            Arg::Greedy => "minecraft:greedy_string",
            Arg::GameProfile => "minecraft:game_profile",
            Arg::GameMode => "minecraft:gamemode",
            Arg::Vec3 => "minecraft:vec3",
            Arg::Item => "minecraft:item_stack",
            Arg::Message => "minecraft:message",
            Arg::Time { .. } => "minecraft:time",
        }
    }

    /// Argument type id and properties as sent in the tree.
    pub fn encode(self) -> Vec<u8> {
        let mut out = Vec::new();
        let id =
            vanadite_data::static_registry_id("minecraft:command_argument_type", self.type_name())
                .unwrap_or_else(|| {
                    panic!(
                        "argument type {} missing from generated data",
                        self.type_name()
                    )
                });
        write_var_int(&mut out, id as i32);
        let bounds = |out: &mut Vec<u8>, min: Option<i32>, max: Option<i32>| {
            out.push(u8::from(min.is_some()) | u8::from(max.is_some()) << 1);
            for v in [min, max].into_iter().flatten() {
                out.extend_from_slice(&v.to_be_bytes());
            }
        };
        match self {
            Arg::Entity { single, players } => out.push(u8::from(single) | u8::from(players) << 1),
            Arg::Integer { min, max } => bounds(&mut out, min, max),
            Arg::Time { min } => bounds(&mut out, Some(min), None),
            // Whether coordinates are centred on blocks; vanilla teleport uses `true`.
            Arg::Vec3 => out.push(1),
            Arg::Word
            | Arg::Greedy
            | Arg::GameProfile
            | Arg::GameMode
            | Arg::Item
            | Arg::Message => {}
        }
        out
    }
}

/// A node of a command's syntax.
#[derive(Debug, Clone)]
pub struct Node {
    name: String,
    arg: Option<Arg>,
    executable: bool,
    children: Vec<Node>,
}

/// A literal word.
pub fn lit(name: &str) -> Node {
    Node {
        name: name.to_string(),
        arg: None,
        executable: false,
        children: Vec::new(),
    }
}

/// A typed argument.
pub fn arg(name: &str, arg: Arg) -> Node {
    Node {
        name: name.to_string(),
        arg: Some(arg),
        executable: false,
        children: Vec::new(),
    }
}

impl Node {
    pub fn then(mut self, child: Node) -> Self {
        self.children.push(child);
        self
    }

    /// The command may end at this node.
    pub fn exec(mut self) -> Self {
        self.executable = true;
        self
    }

    #[cfg(test)]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Builds the `Commands` packet for the given top-level commands.
pub fn packet(commands: &[Node]) -> p::Commands {
    let mut nodes = vec![CommandNode {
        flags: f::ROOT,
        children: Vec::new(),
        redirect: None,
        name: None,
        argument: None,
        suggestions: None,
    }];
    for c in commands {
        let i = flatten(c, &mut nodes);
        nodes[0].children.push(i);
    }
    p::Commands { nodes, root: 0 }
}

fn flatten(node: &Node, out: &mut Vec<CommandNode>) -> i32 {
    let index = out.len();
    let mut flags = if node.arg.is_some() {
        f::ARGUMENT
    } else {
        f::LITERAL
    };
    if node.executable {
        flags |= f::EXECUTABLE;
    }
    out.push(CommandNode {
        flags,
        children: Vec::new(),
        redirect: None,
        name: Some(node.name.clone()),
        argument: node.arg.map(Arg::encode),
        suggestions: None,
    });
    let children: Vec<i32> = node.children.iter().map(|c| flatten(c, out)).collect();
    out[index].children = children;
    index as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_encodings_match_the_reference() {
        // Bytes produced by the official 26.4 serializers.
        assert_eq!(
            Arg::Entity {
                single: true,
                players: true
            }
            .encode(),
            [0x0c, 0x03]
        );
        assert_eq!(
            Arg::Entity {
                single: false,
                players: false
            }
            .encode(),
            [0x0c, 0x00]
        );
        assert_eq!(
            Arg::Integer {
                min: None,
                max: None
            }
            .encode(),
            [0x18, 0x00]
        );
        assert_eq!(
            Arg::Integer {
                min: Some(1),
                max: Some(64)
            }
            .encode(),
            [0x18, 0x03, 0, 0, 0, 1, 0, 0, 0, 0x40]
        );
        assert_eq!(Arg::Word.encode(), [0x3e]);
        assert_eq!(Arg::Greedy.encode(), [0x14]);
        assert_eq!(Arg::GameProfile.encode(), [0x12]);
        assert_eq!(Arg::GameMode.encode(), [0x13]);
        assert_eq!(Arg::Vec3.encode(), [0x3d, 0x01]);
        assert_eq!(Arg::Item.encode(), [0x1c]);
        assert_eq!(Arg::Message.encode(), [0x21]);
        assert_eq!(Arg::Time { min: 0 }.encode(), [0x3a, 0x01, 0, 0, 0, 0]);
    }

    #[test]
    fn tree_is_flattened_depth_first() {
        let tp = lit("tp").then(
            arg(
                "destination",
                Arg::Entity {
                    single: true,
                    players: false,
                },
            )
            .exec(),
        );
        let pkt = packet(&[tp, lit("list").exec()]);
        assert_eq!(pkt.nodes.len(), 4);
        assert_eq!(pkt.nodes[0].children, [1, 3]);
        assert_eq!(pkt.nodes[1].children, [2]);
        assert_eq!(pkt.nodes[2].flags, f::ARGUMENT | f::EXECUTABLE);
        assert_eq!(pkt.nodes[3].flags, f::LITERAL | f::EXECUTABLE);
    }
}
