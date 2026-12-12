# Vanadite World Format (VWF) — specification, version 1

VWF is the default on-disk format of Vanadite. File extension: `.vnd`. All integers are
**little-endian**. Checksums are CRC-32 (IEEE 802.3 polynomial, as in zlib).

Design goals: crash safety without a journal, independent locking per region file, low
write amplification (only changed chunks are written), detection of corruption, and
independence from version-specific numeric ids.

## Directory layout

```text
<world>/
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
| 4 × n | Type-specific integers (i32); for furnaces: remaining burn time, burn time of the
  current fuel, cooking progress and total cooking time, in ticks |

Item components (durability, enchantments, names) are not stored yet.

Names unknown to the reading version (for example blocks removed in a newer version) are
reported and replaced by `minecraft:air` or `minecraft:plains`. Converters must list such
replacements to the user.

## Record files (`level.vnd`, `players/*.vnd`)

| Size | Field |
| --- | --- |
| 8 | Magic `VNDRECD\0` |
| 4 | Kind: `LEVL` or `PLYR` |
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

**PLYR, version 1:** name (string), dimension (string), x, y, z (3 × f64), yaw, pitch
(2 × f32), game mode (u8: 0 survival, 1 creative, 2 adventure, 3 spectator),
selected hotbar slot (u8).

**PLYR, version 2:** version 1 followed by the inventory: a u8 count, then per stack the slot
(u8, player menu numbering: 5 to 8 armour, 9 to 35 main, 36 to 44 hotbar, 45 off hand), the item
name (string such as `minecraft:stone`) and the count (u8). Item names instead of numeric ids keep
inventories valid across Minecraft versions. Version 1 records read as an empty inventory.

## Versioning

New fields require a new version number in the header or record and are read alongside
older versions. Readers must refuse versions they do not know rather than guess.
