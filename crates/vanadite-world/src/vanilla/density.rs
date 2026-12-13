//! An interpreter for `worldgen/density_function` trees. Functions are parsed once per world
//! into a flat node graph in which named references are shared, and evaluated in single
//! precision at block positions.
//!
//! Evaluation goes through a [`Sampler`], which memoises `cache` nodes by the axes they depend
//! on, so that functions that only vary horizontally are computed once per column.

use std::collections::HashMap;

use serde_json::Value;

use super::noise::{BlendedNoise, NoiseParameters, NormalNoise, lerp};
use super::random::Positional;

/// Index of a node in a [`Graph`].
pub type NodeId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn parse(value: &Value) -> Result<Self, String> {
        match value.as_str() {
            Some("x") => Ok(Self::X),
            Some("y") => Ok(Self::Y),
            Some("z") => Ok(Self::Z),
            other => Err(format!("unknown axis {other:?}")),
        }
    }

    fn of(self, x: i32, y: i32, z: i32) -> i32 {
        match self {
            Self::X => x,
            Self::Y => y,
            Self::Z => z,
        }
    }

    fn bit(self) -> u8 {
        match self {
            Self::X => 1,
            Self::Y => 2,
            Self::Z => 4,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Unary {
    Abs,
    Square,
    Cube,
    HalfNegative,
    QuarterNegative,
    Squeeze,
    Negate,
}

#[derive(Debug, Clone, Copy)]
enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

/// A spline: a coordinate function and control points with values and derivatives.
#[derive(Debug, Clone)]
pub struct Spline {
    coordinate: NodeId,
    locations: Vec<f32>,
    values: Vec<SplineValue>,
    derivatives: Vec<f32>,
}

#[derive(Debug, Clone)]
enum SplineValue {
    Constant(f32),
    Nested(Box<Spline>),
}

#[derive(Debug)]
enum Node {
    Constant(f32),
    Unary(Unary, NodeId),
    Binary(Binary, NodeId, NodeId),
    Clamp {
        input: NodeId,
        min: f32,
        max: f32,
    },
    RangeChoice {
        input: NodeId,
        min: f32,
        max: f32,
        inside: NodeId,
        outside: NodeId,
    },
    IntervalSelect {
        input: NodeId,
        thresholds: Vec<f32>,
        functions: Vec<NodeId>,
    },
    Lerp {
        alpha: NodeId,
        first: NodeId,
        second: NodeId,
    },
    Gradient {
        axis: Axis,
        from: i32,
        to: i32,
        from_value: f32,
        to_value: f32,
    },
    Noise {
        noise: usize,
        xz_scale: f64,
        y_scale: f64,
        shift: [Option<NodeId>; 3],
    },
    ShiftA(usize),
    ShiftB(usize),
    Blended(Box<BlendedNoise>),
    Spline(Box<Spline>),
    /// Linear upscaling: the input sampled at cell corners and interpolated.
    Upscale {
        input: NodeId,
        cells: [i32; 3],
    },
    Slice {
        axis: Axis,
        coordinate: i32,
        input: NodeId,
    },
    FindTopSurface {
        density: NodeId,
        upper_bound: NodeId,
        lower_bound: i32,
        cell_height: i32,
    },
    Cache(NodeId),
}

/// A parsed set of density functions for one world seed.
#[derive(Debug)]
pub struct Graph {
    nodes: Vec<Node>,
    /// The axes each node depends on (bit set of [`Axis::bit`]).
    axes: Vec<u8>,
    names: HashMap<String, NodeId>,
    noises: Vec<NormalNoise>,
    noise_ids: HashMap<String, usize>,
}

/// The parsing context: the data definitions and the world's random derivation.
struct Parser<'a> {
    functions: &'a serde_json::Map<String, Value>,
    noise_defs: &'a serde_json::Map<String, Value>,
    positional: Positional,
    graph: Graph,
}

fn number(value: &Value, what: &str) -> Result<f64, String> {
    value
        .as_f64()
        .ok_or_else(|| format!("{what} must be a number, got {value}"))
}

impl Parser<'_> {
    fn push(&mut self, node: Node, axes: u8) -> NodeId {
        self.graph.nodes.push(node);
        self.graph.axes.push(axes);
        self.graph.nodes.len() - 1
    }

    fn axes(&self, id: NodeId) -> u8 {
        self.graph.axes[id]
    }

    fn noise(&mut self, name: &Value) -> Result<usize, String> {
        let name = name.as_str().ok_or("noise must be a name")?;
        if let Some(&id) = self.graph.noise_ids.get(name) {
            return Ok(id);
        }
        let params = NoiseParameters::parse(
            self.noise_defs
                .get(name)
                .ok_or_else(|| format!("unknown noise {name}"))?,
        )?;
        self.graph
            .noises
            .push(NormalNoise::named(&self.positional, name, &params));
        let id = self.graph.noises.len() - 1;
        self.graph.noise_ids.insert(name.to_owned(), id);
        Ok(id)
    }

    fn named(&mut self, name: &str) -> Result<NodeId, String> {
        if let Some(&id) = self.graph.names.get(name) {
            return Ok(id);
        }
        let json = self
            .functions
            .get(name)
            .ok_or_else(|| format!("unknown density function {name}"))?;
        let id = self.parse(json).map_err(|e| format!("{name}: {e}"))?;
        self.graph.names.insert(name.to_owned(), id);
        Ok(id)
    }

    fn field(&mut self, json: &Value, key: &str) -> Result<NodeId, String> {
        self.parse(&json[key]).map_err(|e| format!("{key}: {e}"))
    }

    fn parse(&mut self, json: &Value) -> Result<NodeId, String> {
        match json {
            Value::Number(n) => {
                let value = n.as_f64().ok_or("invalid number")? as f32;
                return Ok(self.push(Node::Constant(value), 0));
            }
            Value::String(name) => return self.named(name),
            Value::Object(_) => {}
            other => return Err(format!("not a density function: {other}")),
        }
        let kind = json["type"]
            .as_str()
            .ok_or("density function without type")?;
        let kind = kind.strip_prefix("minecraft:").unwrap_or(kind);
        let unary = |op| -> Option<Unary> { Some(op) };
        let op = match kind {
            "abs" => unary(Unary::Abs),
            "square" => unary(Unary::Square),
            "cube" => unary(Unary::Cube),
            "half_negative" => unary(Unary::HalfNegative),
            "quarter_negative" => unary(Unary::QuarterNegative),
            "squeeze" => unary(Unary::Squeeze),
            "negate" => unary(Unary::Negate),
            _ => None,
        };
        if let Some(op) = op {
            let input = self.field(json, "input")?;
            let axes = self.axes(input);
            return Ok(self.push(Node::Unary(op, input), axes));
        }
        let binary = match kind {
            "add" => Some(Binary::Add),
            "sub" => Some(Binary::Sub),
            "mul" => Some(Binary::Mul),
            "div" => Some(Binary::Div),
            "min" => Some(Binary::Min),
            "max" => Some(Binary::Max),
            _ => None,
        };
        if let Some(op) = binary {
            let left = self.field(json, "left")?;
            let right = self.field(json, "right")?;
            let axes = self.axes(left) | self.axes(right);
            return Ok(self.push(Node::Binary(op, left, right), axes));
        }
        match kind {
            "constant" => {
                let value = number(&json["argument"], "argument")? as f32;
                Ok(self.push(Node::Constant(value), 0))
            }
            "clamp" => {
                let input = self.field(json, "input")?;
                let node = Node::Clamp {
                    input,
                    min: number(&json["min"], "min")? as f32,
                    max: number(&json["max"], "max")? as f32,
                };
                let axes = self.axes(input);
                Ok(self.push(node, axes))
            }
            "range_choice" => {
                let input = self.field(json, "input")?;
                let inside = self.field(json, "when_in_range")?;
                let outside = self.field(json, "when_out_of_range")?;
                let axes = self.axes(input) | self.axes(inside) | self.axes(outside);
                let node = Node::RangeChoice {
                    input,
                    min: number(&json["min_inclusive"], "min_inclusive")? as f32,
                    max: number(&json["max_exclusive"], "max_exclusive")? as f32,
                    inside,
                    outside,
                };
                Ok(self.push(node, axes))
            }
            "interval_select" => {
                let input = self.field(json, "input")?;
                let thresholds = json["thresholds"]
                    .as_array()
                    .ok_or("interval_select without thresholds")?
                    .iter()
                    .map(|t| number(t, "threshold").map(|t| t as f32))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut axes = self.axes(input);
                let mut functions = Vec::new();
                for f in json["functions"]
                    .as_array()
                    .ok_or("interval_select without functions")?
                {
                    let id = self.parse(f)?;
                    axes |= self.axes(id);
                    functions.push(id);
                }
                if functions.len() != thresholds.len() + 1 {
                    return Err("interval_select needs one function more than thresholds".into());
                }
                let node = Node::IntervalSelect {
                    input,
                    thresholds,
                    functions,
                };
                Ok(self.push(node, axes))
            }
            "lerp" => {
                let alpha = self.field(json, "alpha")?;
                let first = self.field(json, "first")?;
                let second = self.field(json, "second")?;
                let axes = self.axes(alpha) | self.axes(first) | self.axes(second);
                Ok(self.push(
                    Node::Lerp {
                        alpha,
                        first,
                        second,
                    },
                    axes,
                ))
            }
            "gradient" => {
                if !json["tiling"].is_null() && json["tiling"] != "clamp_to_edge" {
                    return Err(format!("unsupported gradient tiling {}", json["tiling"]));
                }
                let axis = Axis::parse(&json["axis"])?;
                let int = |key: &str| {
                    json[key]
                        .as_i64()
                        .map(|v| v as i32)
                        .ok_or_else(|| format!("gradient {key} must be an integer"))
                };
                let node = Node::Gradient {
                    axis,
                    from: int("from_coordinate")?,
                    to: int("to_coordinate")?,
                    from_value: number(&json["from_value"], "from_value")? as f32,
                    to_value: number(&json["to_value"], "to_value")? as f32,
                };
                Ok(self.push(node, axis.bit()))
            }
            "noise" => {
                let noise = self.noise(&json["noise"])?;
                let xz_scale = number(&json["xz_scale"], "xz_scale")?;
                let y_scale = number(&json["y_scale"], "y_scale")?;
                let mut axes =
                    if xz_scale != 0.0 { 5 } else { 0 } | if y_scale != 0.0 { 2 } else { 0 };
                let mut shift = [None; 3];
                for (slot, key) in shift.iter_mut().zip(["shift_x", "shift_y", "shift_z"]) {
                    if !json[key].is_null() {
                        let id = self.field(json, key)?;
                        axes |= self.axes(id);
                        *slot = Some(id);
                    }
                }
                let node = Node::Noise {
                    noise,
                    xz_scale,
                    y_scale,
                    shift,
                };
                Ok(self.push(node, axes))
            }
            "shift_a" => {
                let noise = self.noise(&json["noise"])?;
                Ok(self.push(Node::ShiftA(noise), 5))
            }
            "shift_b" => {
                let noise = self.noise(&json["noise"])?;
                Ok(self.push(Node::ShiftB(noise), 5))
            }
            "old_blended_noise" => {
                let noise = BlendedNoise::parse(json, &self.positional)?;
                Ok(self.push(Node::Blended(Box::new(noise)), 7))
            }
            "spline" => {
                let spline = self.spline(&json["spline"])?;
                let axes = self.spline_axes(&spline);
                Ok(self.push(Node::Spline(Box::new(spline)), axes))
            }
            "upscale" => {
                let input = self.field(json, "input")?;
                let mut cells = [1; 3];
                for (cell, key) in cells.iter_mut().zip(["x", "y", "z"]) {
                    let axis = &json[key];
                    if axis["mode"] != "interpolate_linear" {
                        return Err(format!("unsupported upscale mode {}", axis["mode"]));
                    }
                    *cell = axis["cell_size"]
                        .as_i64()
                        .filter(|c| (1..=64).contains(c))
                        .ok_or("upscale cell_size must be 1..=64")?
                        as i32;
                }
                let axes = self.axes(input);
                Ok(self.push(Node::Upscale { input, cells }, axes))
            }
            "slice" => {
                let axis = Axis::parse(&json["axis"])?;
                let input = self.field(json, "input")?;
                let coordinate = json["coordinate"]
                    .as_i64()
                    .ok_or("slice coordinate must be an integer")?
                    as i32;
                let axes = self.axes(input) & !axis.bit();
                Ok(self.push(
                    Node::Slice {
                        axis,
                        coordinate,
                        input,
                    },
                    axes,
                ))
            }
            "find_top_surface" => {
                let density = self.field(json, "density")?;
                let upper_bound = self.field(json, "upper_bound")?;
                let int = |key: &str| {
                    json[key]
                        .as_i64()
                        .map(|v| v as i32)
                        .ok_or_else(|| format!("find_top_surface {key} must be an integer"))
                };
                let node = Node::FindTopSurface {
                    density,
                    upper_bound,
                    lower_bound: int("lower_bound")?,
                    cell_height: int("cell_height")?.max(1),
                };
                let axes = (self.axes(density) | self.axes(upper_bound)) & !Axis::Y.bit();
                Ok(self.push(node, axes))
            }
            "cache" => {
                let input = self.field(json, "input")?;
                let axes = self.axes(input);
                Ok(self.push(Node::Cache(input), axes))
            }
            // Blending with chunks of older versions and structure terrain adaptation: new
            // worlds without structures blend nothing.
            "blend_alpha" => Ok(self.push(Node::Constant(1.0), 0)),
            "blend_offset" | "beardifier" => Ok(self.push(Node::Constant(0.0), 0)),
            "blend_density" => self.field(json, "input"),
            other => Err(format!("unsupported density function type {other}")),
        }
    }

    fn spline(&mut self, json: &Value) -> Result<Spline, String> {
        let coordinate = self.field(json, "coordinate")?;
        let points = json["points"].as_array().ok_or("spline without points")?;
        if points.is_empty() {
            return Err("spline without points".into());
        }
        let mut spline = Spline {
            coordinate,
            locations: Vec::new(),
            values: Vec::new(),
            derivatives: Vec::new(),
        };
        for point in points {
            spline
                .locations
                .push(number(&point["location"], "location")? as f32);
            spline
                .derivatives
                .push(number(&point["derivative"], "derivative")? as f32);
            let value = &point["value"];
            spline.values.push(match value {
                Value::Number(n) => SplineValue::Constant(n.as_f64().ok_or("value")? as f32),
                _ => SplineValue::Nested(Box::new(self.spline(value)?)),
            });
        }
        Ok(spline)
    }

    fn spline_axes(&self, spline: &Spline) -> u8 {
        spline
            .values
            .iter()
            .fold(self.axes(spline.coordinate), |axes, v| match v {
                SplineValue::Constant(_) => axes,
                SplineValue::Nested(nested) => axes | self.spline_axes(nested),
            })
    }
}

impl Graph {
    /// Parses every function reachable from `roots` (names of `functions`).
    pub fn parse(
        functions: &serde_json::Map<String, Value>,
        noises: &serde_json::Map<String, Value>,
        positional: Positional,
        roots: &[&str],
    ) -> Result<Self, String> {
        let mut parser = Parser {
            functions,
            noise_defs: noises,
            positional,
            graph: Graph {
                nodes: Vec::new(),
                axes: Vec::new(),
                names: HashMap::new(),
                noises: Vec::new(),
                noise_ids: HashMap::new(),
            },
        };
        for root in roots {
            parser.named(root)?;
        }
        Ok(parser.graph)
    }

    /// Parses an inline definition into the graph, resolving names as needed.
    pub fn add(
        &mut self,
        json: &Value,
        functions: &serde_json::Map<String, Value>,
        noises: &serde_json::Map<String, Value>,
        positional: Positional,
    ) -> Result<NodeId, String> {
        let mut parser = Parser {
            functions,
            noise_defs: noises,
            positional,
            graph: std::mem::replace(
                self,
                Graph {
                    nodes: Vec::new(),
                    axes: Vec::new(),
                    names: HashMap::new(),
                    noises: Vec::new(),
                    noise_ids: HashMap::new(),
                },
            ),
        };
        let result = parser.parse(json);
        *self = parser.graph;
        result
    }

    pub fn named(&self, name: &str) -> Option<NodeId> {
        self.names.get(name).copied()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Slots of the memo of a `cache` node.
const CACHE_SLOTS: usize = 64;
/// Slots of the corner memo of an upscaling node.
const CORNER_SLOTS: usize = 4096;

/// A direct-mapped memo from positions to values; a collision only costs a recomputation.
#[derive(Debug, Clone)]
struct Memo {
    slots: Vec<Option<([i32; 3], f32)>>,
}

impl Memo {
    fn new(size: usize) -> Self {
        Self {
            slots: vec![None; size],
        }
    }

    fn slot(&self, key: [i32; 3]) -> usize {
        let h = (key[0] as u32).wrapping_mul(0x9E37_79B1)
            ^ (key[1] as u32).wrapping_mul(0x85EB_CA77)
            ^ (key[2] as u32).wrapping_mul(0xC2B2_AE3D);
        ((h ^ (h >> 15)) as usize) & (self.slots.len() - 1)
    }

    fn get(&self, key: [i32; 3]) -> Option<f32> {
        match self.slots[self.slot(key)] {
            Some((k, v)) if k == key => Some(v),
            _ => None,
        }
    }

    fn put(&mut self, key: [i32; 3], value: f32) {
        let slot = self.slot(key);
        self.slots[slot] = Some((key, value));
    }
}

/// Evaluates a graph, memoising `cache` nodes and the corners of upscaling nodes.
#[derive(Debug)]
pub struct Sampler<'g> {
    graph: &'g Graph,
    memo: Vec<Option<Memo>>,
}

impl<'g> Sampler<'g> {
    pub fn new(graph: &'g Graph) -> Self {
        let memo = graph
            .nodes
            .iter()
            .map(|node| match node {
                Node::Cache(_) => Some(Memo::new(CACHE_SLOTS)),
                Node::Upscale { .. } => Some(Memo::new(CORNER_SLOTS)),
                _ => None,
            })
            .collect();
        Self { graph, memo }
    }

    /// `input` at `key`, through the memo of node `id`.
    fn memoised(&mut self, id: NodeId, input: NodeId, key: [i32; 3], at: [i32; 3]) -> f32 {
        if let Some(value) = self.memo[id].as_ref().and_then(|m| m.get(key)) {
            return value;
        }
        let value = self.sample(input, at[0], at[1], at[2]);
        if let Some(memo) = self.memo[id].as_mut() {
            memo.put(key, value);
        }
        value
    }

    pub fn graph(&self) -> &'g Graph {
        self.graph
    }

    /// The value of node `id` at a block position.
    pub fn sample(&mut self, id: NodeId, x: i32, y: i32, z: i32) -> f32 {
        let graph = self.graph;
        match &graph.nodes[id] {
            Node::Constant(v) => *v,
            Node::Unary(op, input) => {
                let v = self.sample(*input, x, y, z);
                match op {
                    Unary::Abs => v.abs(),
                    Unary::Square => v * v,
                    Unary::Cube => v * v * v,
                    Unary::HalfNegative => {
                        if v < 0.0 {
                            v * 0.5
                        } else {
                            v
                        }
                    }
                    Unary::QuarterNegative => {
                        if v < 0.0 {
                            v * 0.25
                        } else {
                            v
                        }
                    }
                    Unary::Squeeze => {
                        let c = v.clamp(-1.0, 1.0);
                        c / 2.0 - c * c * c / 24.0
                    }
                    Unary::Negate => -v,
                }
            }
            Node::Binary(op, left, right) => {
                let a = self.sample(*left, x, y, z);
                let b = self.sample(*right, x, y, z);
                match op {
                    Binary::Add => a + b,
                    Binary::Sub => a - b,
                    Binary::Mul => a * b,
                    Binary::Div => a / b,
                    Binary::Min => a.min(b),
                    Binary::Max => a.max(b),
                }
            }
            Node::Clamp { input, min, max } => self.sample(*input, x, y, z).clamp(*min, *max),
            Node::RangeChoice {
                input,
                min,
                max,
                inside,
                outside,
            } => {
                let v = self.sample(*input, x, y, z);
                if v >= *min && v < *max {
                    self.sample(*inside, x, y, z)
                } else {
                    self.sample(*outside, x, y, z)
                }
            }
            Node::IntervalSelect {
                input,
                thresholds,
                functions,
            } => {
                let v = self.sample(*input, x, y, z);
                let index = thresholds
                    .iter()
                    .position(|t| v < *t)
                    .unwrap_or(thresholds.len());
                self.sample(functions[index], x, y, z)
            }
            Node::Lerp {
                alpha,
                first,
                second,
            } => {
                let t = self.sample(*alpha, x, y, z);
                if t == 0.0 {
                    self.sample(*first, x, y, z)
                } else if t == 1.0 {
                    self.sample(*second, x, y, z)
                } else {
                    let a = self.sample(*first, x, y, z);
                    let b = self.sample(*second, x, y, z);
                    lerp(t, a, b)
                }
            }
            Node::Gradient {
                axis,
                from,
                to,
                from_value,
                to_value,
            } => {
                let c = axis.of(x, y, z).clamp(*from.min(to), *from.max(to)) - from;
                let factor = (to_value - from_value) / (to - from) as f32;
                from_value + c as f32 * factor
            }
            Node::Noise {
                noise,
                xz_scale,
                y_scale,
                shift,
            } => {
                let mut offset = [0.0_f64; 3];
                for (o, s) in offset.iter_mut().zip(shift) {
                    if let Some(s) = s {
                        *o = f64::from(self.sample(*s, x, y, z));
                    }
                }
                graph.noises[*noise].sample(
                    f64::from(x) * xz_scale + offset[0],
                    f64::from(y) * y_scale + offset[1],
                    f64::from(z) * xz_scale + offset[2],
                )
            }
            Node::ShiftA(noise) => {
                graph.noises[*noise].sample(f64::from(x) * 0.25, 0.0, f64::from(z) * 0.25) * 4.0
            }
            Node::ShiftB(noise) => {
                graph.noises[*noise].sample(f64::from(z) * 0.25, f64::from(x) * 0.25, 0.0) * 4.0
            }
            Node::Blended(noise) => noise.sample(x, y, z),
            Node::Spline(spline) => self.spline(spline, x, y, z),
            Node::Upscale { input, cells } => self.upscale(id, *input, *cells, x, y, z),
            Node::Slice {
                axis,
                coordinate,
                input,
            } => match axis {
                Axis::X => self.sample(*input, *coordinate, y, z),
                Axis::Y => self.sample(*input, x, *coordinate, z),
                Axis::Z => self.sample(*input, x, y, *coordinate),
            },
            Node::FindTopSurface {
                density,
                upper_bound,
                lower_bound,
                cell_height,
            } => {
                let upper = self.sample(*upper_bound, x, 0, z);
                let mut y = (upper / *cell_height as f32).floor() as i32 * cell_height;
                while y > *lower_bound {
                    if self.sample(*density, x, y, z) > 0.0 {
                        return y as f32;
                    }
                    y -= cell_height;
                }
                *lower_bound as f32
            }
            Node::Cache(input) => {
                let axes = graph.axes[id];
                let key = [
                    if axes & 1 != 0 { x } else { 0 },
                    if axes & 2 != 0 { y } else { 0 },
                    if axes & 4 != 0 { z } else { 0 },
                ];
                self.memoised(id, *input, key, [x, y, z])
            }
        }
    }

    fn spline(&mut self, spline: &Spline, x: i32, y: i32, z: i32) -> f32 {
        let at = self.sample(spline.coordinate, x, y, z);
        let n = spline.locations.len();
        // Index of the first point beyond `at`.
        let next = spline.locations.partition_point(|l| at >= *l);
        let value_of = |sampler: &mut Self, i: usize| match &spline.values[i] {
            SplineValue::Constant(v) => *v,
            SplineValue::Nested(nested) => sampler.spline(nested, x, y, z),
        };
        if next == 0 || next == n {
            let i = if next == 0 { 0 } else { n - 1 };
            let v = value_of(self, i);
            return v + spline.derivatives[i] * (at - spline.locations[i]);
        }
        let (i, j) = (next - 1, next);
        let (x0, x1) = (spline.locations[i], spline.locations[j]);
        let v0 = value_of(self, i);
        let v1 = value_of(self, j);
        // Cubic Hermite interpolation with the point derivatives as tangents.
        let width = x1 - x0;
        let rise = v1 - v0;
        let t = (at - x0) / width;
        let start = spline.derivatives[i] * width - rise;
        let end = -spline.derivatives[j] * width + rise;
        (v0 + t * rise) + t * (1.0 - t) * (start + t * (end - start))
    }

    /// Linear upscaling of `input`: corner samples blended by weight along x, then z, then y.
    #[allow(clippy::too_many_arguments)]
    fn upscale(
        &mut self,
        id: NodeId,
        input: NodeId,
        cells: [i32; 3],
        x: i32,
        y: i32,
        z: i32,
    ) -> f32 {
        let [cx, cy, cz] = cells;
        let (bx, by, bz) = (
            x.div_euclid(cx) * cx,
            y.div_euclid(cy) * cy,
            z.div_euclid(cz) * cz,
        );
        let (tx, ty, tz) = (
            (x - bx) as f32 / cx as f32,
            (y - by) as f32 / cy as f32,
            (z - bz) as f32 / cz as f32,
        );
        let mut corner = |dx: i32, dy: i32, dz: i32| {
            let at = [bx + dx, by + dy, bz + dz];
            self.memoised(id, input, at, at)
        };
        if tx == 0.0 && ty == 0.0 && tz == 0.0 {
            return corner(0, 0, 0);
        }
        let mut along_x = |dy, dz| {
            if tx == 0.0 {
                corner(0, dy, dz)
            } else {
                blend(tx, corner(0, dy, dz), corner(cx, dy, dz))
            }
        };
        let mut plane = |dy| {
            if tz == 0.0 {
                along_x(dy, 0)
            } else {
                let a = along_x(dy, 0);
                let b = along_x(dy, cz);
                blend(tz, a, b)
            }
        };
        if ty == 0.0 {
            plane(0)
        } else {
            let a = plane(0);
            let b = plane(cy);
            blend(ty, a, b)
        }
    }
}

/// Weighted interpolation, as used by upscaling.
fn blend(t: f32, a: f32, b: f32) -> f32 {
    a * (1.0 - t) + b * t
}
