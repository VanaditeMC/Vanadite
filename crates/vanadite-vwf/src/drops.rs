//! Atomic overworld item and experience snapshots. Entity ids and watchers are runtime-only.
use crate::{
    VwfError, VwfWorld,
    record::{FieldReader, Fields, read_record, write_record},
};

const KIND: [u8; 4] = *b"DROP";
#[derive(Clone, Debug, PartialEq)]
pub struct DropData {
    pub pos: (f64, f64, f64),
    pub velocity: [f64; 3],
    pub age: u32,
    pub delay: u32,
    /// Empty for experience orbs.
    pub item: String,
    pub amount: u32,
}

impl DropData {
    fn read(r: &mut FieldReader<'_>) -> Option<Self> {
        let d = Self {
            pos: (r.f64()?, r.f64()?, r.f64()?),
            velocity: [r.f64()?, r.f64()?, r.f64()?],
            age: r.i32()?.try_into().ok()?,
            delay: r.i32()?.try_into().ok()?,
            item: r.str()?,
            amount: r.i32()?.try_into().ok()?,
        };
        ([d.pos.0, d.pos.1, d.pos.2].iter().all(|v| v.abs() < 3.1e7)
            && d.velocity.iter().all(|v| v.abs() < 100.0)
            && (1..=if d.item.is_empty() { 2477 } else { 99 }).contains(&d.amount)
            && d.age < 6000)
            .then_some(d)
    }
}

impl VwfWorld {
    pub fn load_drops(&self) -> Result<Vec<DropData>, VwfError> {
        let path = self.root().join("drops.vnd");
        let Some((version, payload)) = read_record(&path, KIND)? else {
            return Ok(vec![]);
        };
        if version != 1 {
            return Err(VwfError::UnsupportedVersion { path, version });
        }
        let mut r = FieldReader(&payload);
        let mut drops = vec![];
        while !r.0.is_empty() {
            drops.push(DropData::read(&mut r).ok_or_else(|| VwfError::Corrupt {
                path: path.clone(),
                reason: "invalid drop record".into(),
            })?);
        }
        Ok(drops)
    }

    pub fn save_drops(&self, drops: &[DropData]) -> Result<(), VwfError> {
        write_record(
            &self.root().join("drops.vnd"),
            KIND,
            1,
            &Self::encode_drops(drops),
        )
    }

    pub(crate) fn encode_drops(drops: &[DropData]) -> Vec<u8> {
        let mut f = Fields::default();
        for d in drops {
            f.f64(d.pos.0).f64(d.pos.1).f64(d.pos.2);
            for v in d.velocity {
                f.f64(v);
            }
            f.i32(d.age as i32)
                .i32(d.delay as i32)
                .str(&d.item)
                .i32(d.amount as i32);
        }
        f.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drops_round_trip_and_clear() {
        let dir = tempfile::tempdir().expect("tmp");
        let w = VwfWorld::open(dir.path()).expect("open");
        let d = DropData {
            pos: (-2.5, 65., 7.),
            velocity: [0.1, -0.01, 0.0],
            age: 375,
            delay: 5,
            item: "minecraft:iron_axe[damage=132]".into(),
            amount: 1,
        };
        let set = [
            d.clone(),
            DropData {
                item: String::new(),
                amount: 37,
                ..d
            },
        ];
        w.save_drops(&set).expect("save");
        assert_eq!(w.load_drops().expect("load"), set);
        w.save_drops(&[]).expect("empty");
        assert!(w.load_drops().expect("reload").is_empty());
    }
}
