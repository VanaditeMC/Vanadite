# Vanadite World Format (VWF) — specification, version 1

VWF is the default on-disk format of Vanadite. File extension: `.vnd`. All integers are
**little-endian**. Checksums are CRC-32 (IEEE 802.3 polynomial, as in zlib).

Region files support independent locking, checksum verification and recovery of
individual writes. A temporary world journal groups dirty chunks and record files into
a single checkpoint. Items and block states use names across versions.

## Directory layout

```text
<world>/
  checkpoint.vnd                       pending overworld checkpoint (CKPT), only during save or recovery
  drops.vnd                            items and XP orbs (DROP)
  session.lock                         exclusive OS file lock held while a server uses the world
  level.vnd                            world metadata (record file, kind LEVL)
  players/<uuid>.vnd                   player data (record file, kind PLYR); <uuid> is hyphenated
  dimensions/<namespace>/<path>/region/r.<x>.<z>.vnd   region files
```

`dimensions/minecraft/overworld/region/r.0.-1.vnd` holds chunks x 0..31, z −32..−1.

## Region files

A region file stores up to 32 × 32 chunks. The chunk at chunk coordinates `(cx, cz)` lives
in region `(cx >> 5, cz >> 5)` (arithmetic shift) at index
`(cz mod 32) * 32 + (cx mod 32)` (mod is the non-negative remainder).

### Header (64 bytes, offset 0)

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 8 | Magic `VNDREGN\0` |
| 8 | 2 | Format version, currently `1` |
| 10 | 2 | Reserved, 0 |
| 12 | 4 | Region x (i32) |
| 16 | 4 | Region z (i32) |
| 20 | 4 | Number of slots, `1024` |
| 24 | 36 | Reserved, 0 |
| 60 | 4 | CRC-32 of bytes 0..60 |

Readers must reject files whose magic, version, header checksum or coordinates do not match.

### Slot tables (offsets 64 and 64 + 16 396)

There are two slot tables, **A** and **B**, each 16 396 bytes:

| Size | Field |
| --- | --- |
| 8 | Sequence number (u64) |
| 1024 × 16 | Entries |
| 4 | CRC-32 of the sequence number and all entries |

Entry (16 bytes):

| Size | Field |
| --- | --- |
| 8 | Offset of the chunk blob in the file (u64) |
| 4 | Length of the blob in bytes (u32); `0` = chunk not present |
| 4 | CRC-32 of the blob |

The **active** table is the valid table (checksum matches) with the higher sequence number.
If only one table is valid it is active. If neither is valid the file is damaged and must
not be modified automatically.

Chunk data starts at offset 32 856 (`64 + 2 × 16 396`).

### Writing (crash safety)

1. Append the new blobs to the end of the file. Existing data is never modified in place.
2. Flush the data to stable storage (`fsync`/`FlushFileBuffers`).
3. Write a complete copy of the table, with the new entries and `sequence = active + 1`,
   into the **inactive** table slot.
4. Flush again. The written table is now active.

A crash before step 4 completes leaves the previous table intact and active. Blobs
appended but not yet published are unreferenced garbage. A torn table write is detected
by its checksum.

### Compaction

When unreferenced space reaches 1 MiB and exceeds the live data, the writer creates
`r.<x>.<z>.vnd.tmp` holding a header, both tables (identical, with a higher sequence number)
and only the live blobs. It flushes that file and atomically renames it over the original.

### Reading

A reader takes the entry from the active table and checks that the blob lies within the
file and matches its CRC-32. A mismatch is an error. Implementations must not silently
replace damaged chunks with newly generated ones.

## Chunk blobs

| Size | Field |
| --- | --- |
| 1 | Compression: `0` = none, `1` = zlib (RFC 1950) |
| 4 | Uncompressed payload length (u32), at most 64 MiB |
| … | Payload, compressed as indicated |

### Chunk payload (version 2)

| Size | Field |
| --- | --- |
| 2 | Chunk payload version, `2` (`1` is read as version 2 without block entities) |
| 4 | Minecraft data version of the writer (informational) |
| 4 | Chunk x (i32) |
| 4 | Chunk z (i32) |
| 4 | Minimum y of the dimension (i32) |
| 2 | Number of sections (u16), bottom to top |
| … | Block-state name table |
| … | Biome name table |
| … | Sections |
| … | Block entities (version 2) |

A **name table** is a u32 count followed by that many strings. Each string is a u16 byte
length and UTF-8 bytes.

- Block states use the canonical form `namespace:block[prop=value,...]`, with properties
  in the game's declaration order. Properties are omitted when the block has none, e.g.
  `minecraft:oak_log[axis=y]` or `minecraft:stone`.
- Biomes use their identifiers, e.g. `minecraft:plains`.

Each **section** holds a block container (4096 entries, index `y * 256 + z * 16 + x`)
followed by a biome container (64 entries, index `y * 16 + z * 4 + x` over 4×4×4 cells).
This is the on-disk resolution. Protocol 778 transmits 4096 biome entries per level
section. Each VWF sample supplies the biome of the 64 blocks in its cell.

A **container** has these fields:

| Size | Field |
| --- | --- |
| 2 | Palette length `n` (u16, 1 ≤ n ≤ number of entries) |
| 4 × n | Palette: indices into the matching name table (u32) |
| 1 | Bits per entry `b = ceil(log2(n))`; present only if `n > 1` |
| 8 × ⌈entries / ⌊64 / b⌋⌉ | Packed indices; present only if `n > 1` |

Packed indices are stored ⌊64/b⌋ per u64, starting at the least significant bit. An index
never spans two u64 values.

The **block entities** are a u32 count followed by that many entries:

| Size | Field |
| --- | --- |
| 12 | Block position x, y, z (3 × i32, absolute) |
| … | Type (string), e.g. `minecraft:chest` |
| 2 | Number of item stacks (u16) |
| … | Per stack: slot (u8), item name (string), count (u8) |
| 1 | Number of integers (u8) |
| 4 × n | Type-specific integers (i32) |

Furnaces store remaining burn ticks, initial burn ticks, cooking progress and cooking
duration, followed by accumulated XP in thousandths (default 0 if absent). A hopper
stores its transfer cooldown in ticks, 0 to 8. The saved cooldown reflects the last
inventory change and can add a short delay on reload.

An item key is a namespaced item name with an optional bracketed comma-separated
list of integer fields. For example, `minecraft:iron_pickaxe[damage=8,minecraft:efficiency=3]`
has eight points of wear and Efficiency III. The server supports up to eight
enchantments. Other custom components remain unsupported. The same key format is
used for players, containers and drops.

Names unknown to the reading version (for example blocks removed in a newer version) are
reported and replaced by `minecraft:air` or `minecraft:plains`. Converters must list such
replacements to the user.

## Record files

| Size | Field |
| --- | --- |
| 8 | Magic `VNDRECD\0` |
| 4 | Kind (`LEVL`, `PLYR`, `DROP` or `CKPT`) |
| 2 | Record version |
| 4 | Payload length (u32) |
| … | Payload |
| 4 | CRC-32 of all preceding bytes |

Records are written to `<name>.vnd.tmp`, flushed, and atomically renamed into place.

In payloads, strings are a u16 byte length followed by UTF-8; f32/f64 are IEEE 754.

**LEVL, version 1:** name (string), seed (i64), generator (string), spawn x, y, z (3 × i32),
game time (i64), data version (i32).

**LEVL, version 2:** version 1 followed by day time (i64, ticks of the overworld day clock) and
daylight cycle (u8: 1 the day clock advances, 0 it is frozen). Version 1 records read as day
time 0 with the cycle enabled.

**LEVL v3** appends keep inventory and natural health regeneration (two u8 flags,
defaults 0 and 1). **LEVL v4** then appends the weather cycle flag (u8), weather
(u8, 0 clear, 1 rain, 2 thunder), remaining ticks (i32), random tick speed (u8)
and mob spawning flag (u8). Older levels enable weather and spawning and start clear
with speed 3. Two lists follow, each prefixed with its i32 entry count.

- Mob entries contain kind (string), position (3 × f64), health (f32), age (i32,
  negative for babies, positive for breeding cooldown) and remaining love ticks (i32).
- Scheduled block entries contain the due game tick (i64) and position (3 × i32).

**PLYR, version 1:** name (string), dimension (string), x, y, z (3 × f64), yaw, pitch
(2 × f32), game mode (u8: 0 survival, 1 creative, 2 adventure, 3 spectator),
selected hotbar slot (u8).

**PLYR, version 2:** version 1 followed by the inventory: a u8 count, then per stack the slot
(u8, player menu numbering: 5 to 8 armour, 9 to 35 main, 36 to 44 hotbar, 45 off hand), the item
name (string such as `minecraft:stone`) and the count (u8). Item names instead of numeric ids keep
inventories valid across Minecraft versions. Version 1 records read as an empty inventory.

**PLYR v3** extends the slot mapping with the 2×2 grid (1–4), ender chest (46–72),
cursor (73) and crafting table (74–82). Slot 0 is computed. The two grids and
cursor return to inventory on login, with overflow dropped. The survival fields
follow the last stack in this order.

| Bytes | Field |
| --- | --- |
| 4 | Health (f32) |
| 4 | Food (i32) |
| 8 | Saturation and exhaustion (2 × f32) |
| 12 | Food timer, air supply and fire ticks (3 × i32) |
| 8 | Fall distance (f64) |
| 4 | Total experience (i32) |

Older records default to full health, food and air, saturation 5 and zero XP.

**DROP v1** repeats entries to the end of the payload. Each contains position and
velocity (6 × f64), age and pickup delay (2 × i32), item key (string, empty for an
XP orb) and item count or XP value (i32). A missing file means no dropped entities.

### Checkpoint and recovery

**CKPT v1** embeds the following data. Each blob starts with a nonnegative i32 byte
length. Record blobs contain the payload without the outer record header or CRC.

1. LEVL v4 blob and DROP v1 blob.
2. Player count (i32), then that many pairs of hyphenated UUID (string) and PLYR v3 blob.
3. Repeated chunk x and z (2 × i32) and encoded overworld chunk blob until EOF.

Publish the checksummed journal before applying any part of the batch. Update region
files, player records, dropped entities and level in that order. Remove the journal
only after successful writes. After acquiring the session lock, replay any remaining
journal before loading the level. Replay replaces state and is safe to repeat after
a partial application. An unreadable or unsupported journal must remain intact and
prevent opening the world. The server ignores unfinished temporary files.

The journal covers an interrupted save after publication. Changes since the last
published checkpoint can be lost. Filesystem durability on sudden power loss has
not been validated. Back up the entire stopped world before upgrading.

## Versioning

New fields require a new version number in the header or record and are read alongside
older versions. Readers must refuse versions they do not know rather than guess.
