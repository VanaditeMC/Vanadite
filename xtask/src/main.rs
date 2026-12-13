//! Developer tasks for the Vanadite workspace.
//!
//! * `cargo xtask extract-data` downloads the official Minecraft server jar for the pinned version
//!   (see `minecraft-version.txt`), verifies its SHA-1 against Mojang's metadata, runs Mojang's data
//!   generator and writes a normalized `data/generated/vanadite-data.json`. That file is generated
//!   locally and in CI; it is never committed.
//! * `cargo xtask check-version` reports whether Mojang has published a newer stable release.
//! * `cargo xtask set-version <id>` pins another version (run `extract-data` afterwards).
//!
//! Java is only required for this development-time step; Vanadite itself never needs a JVM.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};

const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

/// Registries the server must send to the client during the configuration phase, in the order the
/// vanilla client expects them to be known. Paths are relative to `data/minecraft/`.
const SYNCHRONIZED_REGISTRIES: &[&str] = &[
    "worldgen/biome",
    "chat_type",
    "trim_pattern",
    "trim_material",
    "wolf_variant",
    "wolf_sound_variant",
    "pig_variant",
    "pig_sound_variant",
    "frog_variant",
    "cat_variant",
    "cat_sound_variant",
    "cow_variant",
    "cow_sound_variant",
    "chicken_variant",
    "chicken_sound_variant",
    "zombie_nautilus_variant",
    "painting_variant",
    "sulfur_cube_archetype",
    "dimension_type",
    "damage_type",
    "banner_pattern",
    "enchantment",
    "jukebox_song",
    "instrument",
    "test_environment",
    "test_instance",
    "dialog",
    "world_clock",
    "timeline",
    "decorated_pot_pattern",
    "block_transformer",
    "worldgen/block_state_provider",
    "block_sound_set",
    "dispense_behavior",
];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = workspace_root()?;
    match args.first().map(String::as_str) {
        Some("extract-data") => extract_data(&root),
        Some("rebuild-gameplay") => {
            let cache = root.join(".mcdata").join(pinned_version(&root)?);
            let output = gameplay(
                &cache.join("generated"),
                &cache.join("block-properties.json"),
            )?;
            fs::write(
                root.join("data/generated/gameplay.json"),
                serde_json::to_vec(&output)?,
            )?;
            Ok(())
        }
        Some("rebuild-worldgen") => {
            let cache = root.join(".mcdata").join(pinned_version(&root)?);
            fs::write(
                root.join("data/generated/worldgen.json"),
                serde_json::to_vec(&worldgen(&cache.join("generated"))?)?,
            )?;
            Ok(())
        }
        Some("noise-probe") => {
            let seed: i64 = args.get(1).map_or(Ok(12345), |s| s.parse())?;
            let version = pinned_version(&root)?;
            let cache = root.join(".mcdata").join(&version);
            let out = cache.join(format!("noise-probe-{seed}.json"));
            println!("Sampling the official noises and density functions for seed {seed} ...");
            java_helper(
                &root,
                &cache.join("work"),
                &version,
                "NoiseProbe",
                &[seed.to_string().as_ref(), "120".as_ref(), out.as_os_str()],
            )?;
            println!("Wrote {}", out.display());
            Ok(())
        }
        Some("worldgen-reference") => {
            let seed: i64 = args.get(1).map_or(Ok(12345), |s| s.parse())?;
            let version = pinned_version(&root)?;
            let cache = root.join(".mcdata").join(&version);
            let out = cache.join(format!("worldgen-{seed}.json"));
            println!("Sampling the official overworld generator for seed {seed} ...");
            java_helper(
                &root,
                &cache.join("work"),
                &version,
                "WorldgenReference",
                &[
                    seed.to_string().as_ref(),
                    "2048".as_ref(),
                    "128".as_ref(),
                    out.as_os_str(),
                ],
            )?;
            println!("Wrote {}", out.display());
            Ok(())
        }
        Some("check-version") => check_version(&root),
        Some("set-version") => {
            let id = args
                .get(1)
                .ok_or_else(|| anyhow!("usage: cargo xtask set-version <version>"))?;
            fs::write(root.join("minecraft-version.txt"), format!("{id}\n"))?;
            println!("Pinned Minecraft {id}. Run `cargo xtask extract-data` next.");
            Ok(())
        }
        _ => {
            eprintln!(
                "usage: cargo xtask <extract-data | rebuild-gameplay | rebuild-worldgen | worldgen-reference [seed] | noise-probe [seed] | check-version | set-version <id>>"
            );
            std::process::exit(2);
        }
    }
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .context("xtask must live inside the workspace")
}

fn pinned_version(root: &Path) -> Result<String> {
    let text = fs::read_to_string(root.join("minecraft-version.txt"))
        .context("reading minecraft-version.txt")?;
    let version = text.trim().to_owned();
    ensure!(!version.is_empty(), "minecraft-version.txt is empty");
    Ok(version)
}

fn get_json(url: &str) -> Result<Value> {
    let body = ureq::get(url)
        .call()
        .with_context(|| format!("GET {url}"))?
        .body_mut()
        .read_to_string()?;
    Ok(serde_json::from_str(&body)?)
}

fn check_version(root: &Path) -> Result<()> {
    let manifest = get_json(MANIFEST_URL)?;
    let latest = manifest["latest"]["release"]
        .as_str()
        .context("manifest has no latest release")?;
    let pinned = pinned_version(root)?;
    if latest == pinned {
        println!("Up to date: Minecraft {pinned} is the latest stable release.");
    } else {
        println!("Newer stable release available: {latest} (pinned: {pinned}).");
        println!("Run `cargo xtask set-version {latest}` and `cargo xtask extract-data`.");
    }
    Ok(())
}

fn extract_data(root: &Path) -> Result<()> {
    let version = pinned_version(root)?;
    let cache = root.join(".mcdata").join(&version);
    fs::create_dir_all(&cache)?;

    // 1. Resolve and download the official server jar, verifying Mojang's published SHA-1.
    let manifest = get_json(MANIFEST_URL)?;
    let entry = manifest["versions"]
        .as_array()
        .and_then(|v| v.iter().find(|e| e["id"] == version.as_str()))
        .with_context(|| format!("version {version} not found in Mojang's manifest"))?;
    let meta = get_json(entry["url"].as_str().context("version entry without url")?)?;
    let server = &meta["downloads"]["server"];
    let url = server["url"]
        .as_str()
        .context("version has no server download")?;
    let sha1 = server["sha1"]
        .as_str()
        .context("server download without sha1")?;
    let java_major = meta["javaVersion"]["majorVersion"].as_u64().unwrap_or(21);

    let jar = cache.join("server.jar");
    if !jar.exists() || file_sha1(&jar)? != sha1 {
        println!("Downloading Minecraft {version} server jar from Mojang ...");
        let mut bytes = Vec::new();
        ureq::get(url)
            .call()?
            .body_mut()
            .as_reader()
            .read_to_end(&mut bytes)?;
        let actual = hex(&Sha1::digest(&bytes));
        ensure!(
            actual == sha1,
            "SHA-1 mismatch for server.jar: expected {sha1}, got {actual}"
        );
        fs::write(&jar, &bytes)?;
    }

    // 2. Run the official data generator (development time only).
    let generated = cache.join("generated");
    let reports = generated.join("reports");
    if !reports.join("packets.json").exists() {
        check_java(java_major)?;
        println!("Running the Minecraft data generator (Java {java_major}+) ...");
        let work = cache.join("work");
        fs::create_dir_all(&work)?;
        let status = Command::new("java")
            .current_dir(&work)
            .arg("-DbundlerMainClass=net.minecraft.data.Main")
            .arg("-jar")
            .arg(&jar)
            .args(["--reports", "--server", "--output"])
            .arg(&generated)
            .status()
            .context("failed to start `java`")?;
        ensure!(status.success(), "data generator failed with {status}");
    }

    // 3. Block properties the data generator does not report, read from the official jar by our
    //    own helper (development time only).
    let properties = cache.join("block-properties.json");
    if !properties.exists() {
        check_java(java_major)?;
        println!("Reading block properties from the server jar ...");
        block_properties(root, &cache.join("work"), &version, &properties)?;
    }

    // 3. Normalize into the compact file consumed by the vanadite-data build script.
    let out = normalize(&version, &jar, &generated)?;
    let out_dir = root.join("data").join("generated");
    fs::create_dir_all(&out_dir)?;
    let path = out_dir.join("vanadite-data.json");
    fs::write(&path, serde_json::to_vec(&out)?)?;
    let gameplay = gameplay(&generated, &properties)?;
    fs::write(
        out_dir.join("worldgen.json"),
        serde_json::to_vec(&worldgen(&generated)?)?,
    )?;
    fs::write(
        out_dir.join("gameplay.json"),
        serde_json::to_vec(&gameplay)?,
    )?;
    println!(
        "Wrote {} ({} block states, {} packets)",
        path.display(),
        out.block_state_count,
        out.packet_count
    );
    Ok(())
}

fn check_java(required: u64) -> Result<()> {
    let output = Command::new("java").arg("-version").output().context(
        "Java is required for `cargo xtask extract-data` (development time only). Install a JDK and put `java` on PATH.",
    )?;
    let text = String::from_utf8_lossy(&output.stderr);
    let major = text
        .split('"')
        .nth(1)
        .and_then(|v| v.split('.').next())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if major < required {
        bail!(
            "Java {required}+ is required to run the Minecraft {required} data generator, found: {}",
            text.trim()
        );
    }
    Ok(())
}

fn file_sha1(path: &Path) -> Result<String> {
    Ok(hex(&Sha1::digest(fs::read(path)?)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Serialize)]
struct Output {
    game_version: String,
    protocol_version: i64,
    world_version: i64,
    packet_count: usize,
    block_state_count: usize,
    /// state -> direction -> packet name -> id
    packets: BTreeMap<String, BTreeMap<String, BTreeMap<String, i64>>>,
    blocks: Vec<Block>,
    /// Static (built-in) registries, entries ordered by protocol id.
    registries: BTreeMap<String, Vec<String>>,
    /// Data-driven registries synchronized during configuration, in send order, entries sorted.
    synchronized_registries: Vec<(String, Vec<String>)>,
    /// registry -> tag -> resolved numeric ids
    tags: BTreeMap<String, BTreeMap<String, Vec<u32>>>,
    dimension_types: BTreeMap<String, DimensionType>,
    /// Default maximum stack size per item, in `minecraft:item` id order.
    item_max_stack: Vec<u8>,
}

#[derive(Serialize)]
struct Block {
    name: String,
    default_state: u32,
    /// (state id, properties in declaration order)
    states: Vec<(u32, Vec<(String, String)>)>,
}

#[derive(Serialize)]
struct DimensionType {
    min_y: i64,
    height: i64,
    has_skylight: bool,
}

fn read_json(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_str(&text)?)
}

fn version_info(jar: &Path) -> Result<Value> {
    let bytes = fs::read(jar)?;
    let data =
        zip_entry(&bytes, "version.json")?.context("version.json not found in server jar")?;
    Ok(serde_json::from_slice(&data)?)
}

/// Minimal ZIP reader for a single stored or deflated entry (enough for version.json).
fn zip_entry(zip: &[u8], name: &str) -> Result<Option<Vec<u8>>> {
    let le16 = |o: usize| -> Result<usize> {
        Ok(u16::from_le_bytes(zip.get(o..o + 2).context("truncated zip")?.try_into()?) as usize)
    };
    let le32 = |o: usize| -> Result<usize> {
        Ok(u32::from_le_bytes(zip.get(o..o + 4).context("truncated zip")?.try_into()?) as usize)
    };
    let eocd = (0..zip.len().saturating_sub(21))
        .rev()
        .find(|&i| zip[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .context("not a zip file")?;
    let mut p = le32(eocd + 16)?;
    for _ in 0..le16(eocd + 10)? {
        ensure!(
            zip.get(p..p + 4) == Some(&[0x50, 0x4b, 0x01, 0x02][..]),
            "corrupt zip central directory"
        );
        let (method, csize) = (le16(p + 10)?, le32(p + 20)?);
        let (nlen, xlen, clen, local) =
            (le16(p + 28)?, le16(p + 30)?, le16(p + 32)?, le32(p + 42)?);
        let entry_name = zip.get(p + 46..p + 46 + nlen).context("truncated zip")?;
        if entry_name == name.as_bytes() {
            let start = local + 30 + le16(local + 26)? + le16(local + 28)?;
            let raw = zip
                .get(start..start + csize)
                .context("truncated zip entry")?;
            let mut out = Vec::new();
            match method {
                0 => out.extend_from_slice(raw),
                8 => {
                    flate2::read::DeflateDecoder::new(raw).read_to_end(&mut out)?;
                }
                m => bail!("unsupported zip compression method {m}"),
            }
            return Ok(Some(out));
        }
        p += 46 + nlen + xlen + clen;
    }
    Ok(None)
}

fn normalize(version: &str, jar: &Path, generated: &Path) -> Result<Output> {
    let reports = generated.join("reports");
    let data = generated.join("data").join("minecraft");

    let info = version_info(jar)?;
    ensure!(
        info["id"].as_str() == Some(version),
        "server jar reports a different version than {version}"
    );
    let protocol_version = info["protocol_version"]
        .as_i64()
        .context("protocol_version")?;
    let world_version = info["world_version"].as_i64().context("world_version")?;

    // Packets
    let mut packets = BTreeMap::new();
    let mut packet_count = 0;
    for (state, dirs) in as_object(&read_json(&reports.join("packets.json"))?)? {
        let mut by_dir = BTreeMap::new();
        for (dir, list) in as_object(dirs)? {
            let mut ids = BTreeMap::new();
            for (name, info) in as_object(list)? {
                ids.insert(
                    name.clone(),
                    info["protocol_id"].as_i64().context("protocol_id")?,
                );
                packet_count += 1;
            }
            by_dir.insert(dir.clone(), ids);
        }
        packets.insert(state.clone(), by_dir);
    }

    // Blocks
    let mut blocks = Vec::new();
    let mut block_state_count = 0;
    for (name, block) in as_object(&read_json(&reports.join("blocks.json"))?)? {
        let order: Vec<String> = block["properties"]
            .as_object()
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        let mut default_state = None;
        let mut states = Vec::new();
        for state in block["states"].as_array().context("block states")? {
            let id = u32::try_from(state["id"].as_u64().context("state id")?)?;
            if state["default"].as_bool() == Some(true) {
                default_state = Some(id);
            }
            let props = state["properties"].as_object();
            let list = order
                .iter()
                .map(|k| {
                    let v = props
                        .and_then(|p| p.get(k))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    (k.clone(), v.to_owned())
                })
                .collect();
            states.push((id, list));
            block_state_count += 1;
        }
        blocks.push(Block {
            name: name.clone(),
            default_state: default_state.context("block without default")?,
            states,
        });
    }
    blocks.sort_by_key(|b| b.states.first().map(|s| s.0).unwrap_or(0));

    // Static registries
    let mut registries: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, reg) in as_object(&read_json(&reports.join("registries.json"))?)? {
        let mut entries: Vec<(i64, String)> = as_object(&reg["entries"])?
            .iter()
            .map(|(k, v)| Ok((v["protocol_id"].as_i64().context("protocol_id")?, k.clone())))
            .collect::<Result<_>>()?;
        entries.sort();
        for (i, (id, _)) in entries.iter().enumerate() {
            ensure!(*id == i as i64, "registry {name} has non-contiguous ids");
        }
        registries.insert(name.clone(), entries.into_iter().map(|e| e.1).collect());
    }

    // Synchronized data-driven registries
    let mut synchronized_registries = Vec::new();
    for path in SYNCHRONIZED_REGISTRIES {
        let dir = data.join(path);
        ensure!(
            dir.is_dir(),
            "missing generated registry directory {}",
            dir.display()
        );
        let mut names = BTreeSet::new();
        collect_json_names(&dir, &dir, &mut names)?;
        synchronized_registries.push((
            format!("minecraft:{path}"),
            names.into_iter().collect::<Vec<_>>(),
        ));
    }

    // Dimension types
    let mut dimension_types = BTreeMap::new();
    for entry in fs::read_dir(data.join("dimension_type"))? {
        let path = entry?.path();
        let v = read_json(&path)?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("file name")?;
        dimension_types.insert(
            format!("minecraft:{stem}"),
            DimensionType {
                min_y: v["min_y"].as_i64().context("min_y")?,
                height: v["height"].as_i64().context("height")?,
                has_skylight: v["has_skylight"].as_bool().unwrap_or(true),
            },
        );
    }

    // Tags
    let mut id_lookup: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    for (reg, entries) in &registries {
        id_lookup.insert(
            reg.clone(),
            entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.clone(), i as u32))
                .collect(),
        );
    }
    for (reg, entries) in &synchronized_registries {
        id_lookup.insert(
            reg.clone(),
            entries
                .iter()
                .enumerate()
                .map(|(i, e)| (e.clone(), i as u32))
                .collect(),
        );
    }
    let tags = resolve_tags(&data.join("tags"), &id_lookup)?;

    // Default item components: only the maximum stack size is needed so far.
    let components = reports.join("minecraft").join("components").join("item");
    let mut item_max_stack = Vec::new();
    for name in registries.get("minecraft:item").context("item registry")? {
        let file = components.join(format!(
            "{}.json",
            name.strip_prefix("minecraft:").unwrap_or(name)
        ));
        let v = read_json(&file)?;
        let max = v["components"]["minecraft:max_stack_size"]
            .as_u64()
            .with_context(|| format!("max_stack_size of {name}"))?;
        ensure!(
            (1..=99).contains(&max),
            "max_stack_size of {name} out of range"
        );
        item_max_stack.push(max as u8);
    }

    Ok(Output {
        game_version: version.to_owned(),
        protocol_version,
        world_version,
        packet_count,
        block_state_count,
        packets,
        blocks,
        registries,
        synchronized_registries,
        tags,
        dimension_types,
        item_max_stack,
    })
}

fn as_object(v: &Value) -> Result<&Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| anyhow!("expected a JSON object"))
}

fn collect_json_names(base: &Path, dir: &Path, out: &mut BTreeSet<String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_json_names(base, &path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let rel = path.strip_prefix(base)?.with_extension("");
            let rel = rel.to_string_lossy().replace('\\', "/");
            out.insert(format!("minecraft:{rel}"));
        }
    }
    Ok(())
}

/// Reads every tag file below `tags/`, maps the directory to its registry and resolves nested
/// `#tag` references and optional entries into sorted numeric ids.
fn resolve_tags(
    tags_dir: &Path,
    ids: &BTreeMap<String, BTreeMap<String, u32>>,
) -> Result<BTreeMap<String, BTreeMap<String, Vec<u32>>>> {
    // registry -> tag -> raw values
    let mut raw: BTreeMap<String, BTreeMap<String, Vec<Value>>> = BTreeMap::new();
    let mut files = Vec::new();
    collect_files(tags_dir, &mut files)?;
    for file in files {
        let rel = file.strip_prefix(tags_dir)?.with_extension("");
        let rel = rel.to_string_lossy().replace('\\', "/");
        // Find the longest registry path that prefixes this file.
        let Some(registry) = ids
            .keys()
            .filter_map(|r| r.strip_prefix("minecraft:"))
            .filter(|r| rel.starts_with(&format!("{r}/")))
            .max_by_key(|r| r.len())
            .map(str::to_owned)
        else {
            continue; // tags for registries the client does not receive
        };
        let tag = format!("minecraft:{}", &rel[registry.len() + 1..]);
        let values = read_json(&file)?["values"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        raw.entry(format!("minecraft:{registry}"))
            .or_default()
            .insert(tag, values);
    }

    let mut out = BTreeMap::new();
    for (registry, tags) in &raw {
        let lookup = &ids[registry];
        let mut resolved: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for tag in tags.keys() {
            let mut set = BTreeSet::new();
            let mut stack = vec![tag.clone()];
            let mut seen = BTreeSet::new();
            while let Some(t) = stack.pop() {
                if !seen.insert(t.clone()) {
                    continue;
                }
                for value in tags.get(&t).map(Vec::as_slice).unwrap_or_default() {
                    let (id, required) = match value {
                        Value::String(s) => (s.clone(), true),
                        Value::Object(o) => (
                            o.get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            o.get("required").and_then(Value::as_bool).unwrap_or(true),
                        ),
                        _ => continue,
                    };
                    if let Some(nested) = id.strip_prefix('#') {
                        if tags.contains_key(nested) {
                            stack.push(nested.to_owned());
                        } else if required {
                            bail!("tag {tag} in {registry} references unknown tag {nested}");
                        }
                    } else if let Some(n) = lookup.get(&id) {
                        set.insert(*n);
                    } else if required {
                        bail!("tag {tag} in {registry} references unknown entry {id}");
                    }
                }
            }
            resolved.insert(tag.clone(), set.into_iter().collect());
        }
        out.insert(registry.clone(), resolved);
    }
    Ok(out)
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            out.push(path);
        }
    }
    Ok(())
}

/// Runs `xtask/java/BlockProperties.java` against the server classes that the data generator
/// unpacked into `work`.
fn block_properties(root: &Path, work: &Path, version: &str, out: &Path) -> Result<()> {
    java_helper(root, work, version, "BlockProperties", &[out.as_os_str()])
}

/// Runs one of our helpers in `xtask/java` against the official server jar and its libraries.
fn java_helper(
    root: &Path,
    work: &Path,
    version: &str,
    helper: &str,
    args: &[&std::ffi::OsStr],
) -> Result<()> {
    let server = work
        .join("versions")
        .join(version)
        .join(format!("server-{version}.jar"));
    ensure!(
        server.exists(),
        "{} is missing; delete {} and run extract-data again",
        server.display(),
        work.parent().unwrap_or(work).join("generated").display()
    );
    let mut jars = vec![server];
    collect_jars(&work.join("libraries"), &mut jars)?;
    let separator = if cfg!(windows) { ";" } else { ":" };
    let classpath = jars
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(separator);
    let status = Command::new("java")
        .current_dir(work)
        .arg("-cp")
        .arg(classpath)
        .arg(
            root.join("xtask")
                .join("java")
                .join(format!("{helper}.java")),
        )
        .args(args)
        .status()
        .context("failed to start `java`")?;
    ensure!(status.success(), "{helper} failed with {status}");
    Ok(())
}

fn collect_jars(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_jars(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("jar") {
            out.push(path);
        }
    }
    Ok(())
}

/// Component types kept from the item report.
const ITEM_COMPONENTS: &[&str] = &[
    "minecraft:tool",
    "minecraft:food",
    "minecraft:consumable",
    "minecraft:max_damage",
    "minecraft:attribute_modifiers",
    "minecraft:equippable",
    "minecraft:weapon",
    "minecraft:use_remainder",
    "minecraft:glider",
];

/// Recipe types Vanadite understands.
const RECIPE_TYPES: &[&str] = &[
    "minecraft:crafting_shaped",
    "minecraft:crafting_shapeless",
    "minecraft:crafting_transmute",
    "minecraft:smelting",
    "minecraft:blasting",
    "minecraft:smoking",
    "minecraft:campfire_cooking",
    "minecraft:stonecutting",
];

/// Gameplay data: block physics, item components, block loot tables and recipes.
/// The overworld noise generator definition: noise settings, density functions, noises, material
/// rules and biome parameter points, read by the `vanilla` world generator.
fn worldgen(generated: &Path) -> Result<Value> {
    fn tree(dir: &Path, prefix: &str, out: &mut Map<String, Value>) -> Result<()> {
        for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let path = entry?.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if path.is_dir() {
                tree(&path, &format!("{prefix}{stem}/"), out)?;
            } else {
                out.insert(format!("minecraft:{prefix}{stem}"), read_json(&path)?);
            }
        }
        Ok(())
    }
    let worldgen = generated.join("data").join("minecraft").join("worldgen");
    let mut out = Map::new();
    out.insert(
        "settings".into(),
        read_json(&worldgen.join("noise_settings").join("overworld.json"))?,
    );
    for (key, dir) in [
        ("density_functions", "density_function"),
        ("noises", "noise"),
        ("material_rules", "material_rule"),
        ("material_conditions", "material_condition"),
    ] {
        let mut entries = Map::new();
        tree(&worldgen.join(dir), "", &mut entries)?;
        out.insert(key.into(), Value::Object(entries));
    }
    out.insert(
        "biome_parameters".into(),
        read_json(
            &generated
                .join("reports")
                .join("biome_parameters")
                .join("minecraft")
                .join("overworld.json"),
        )?,
    );
    Ok(Value::Object(out))
}

fn gameplay(generated: &Path, properties: &Path) -> Result<Value> {
    let mut out = read_json(properties)?;
    let obj = out.as_object_mut().context("block properties")?;

    let mut items = Map::new();
    let dir = generated
        .join("reports")
        .join("minecraft")
        .join("components")
        .join("item");
    for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let report = read_json(&path)?;
        let mut kept = Map::new();
        if let Some(components) = report["components"].as_object() {
            for (k, v) in components {
                if ITEM_COMPONENTS.contains(&k.as_str()) {
                    kept.insert(k.trim_start_matches("minecraft:").to_string(), v.clone());
                }
            }
        }
        items.insert(format!("minecraft:{stem}"), Value::Object(kept));
    }
    obj.insert("items".into(), Value::Object(items));

    let mut loot = Map::new();
    let dir = generated
        .join("data")
        .join("minecraft")
        .join("loot_table")
        .join("blocks");
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            loot.insert(format!("minecraft:{stem}"), read_json(&path)?);
        }
    }
    obj.insert("block_loot".into(), Value::Object(loot));

    let mut sound_sets = Map::new();
    for entry in fs::read_dir(generated.join("data/minecraft/block_sound_set"))? {
        let path = entry?.path();
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            sound_sets.insert(format!("minecraft:{stem}"), read_json(&path)?);
        }
    }
    obj.insert("sound_sets".into(), Value::Object(sound_sets));

    let mut predicates = Map::new();
    let dir = generated.join("data").join("minecraft").join("predicate");
    let mut files = Vec::new();
    collect_files(&dir, &mut files)?;
    for path in files {
        let name = path.strip_prefix(&dir)?.with_extension("");
        let name = name.to_string_lossy().replace('\\', "/");
        predicates.insert(format!("minecraft:{name}"), read_json(&path)?);
    }
    obj.insert("predicates".into(), Value::Object(predicates));

    let mut enchantments = Map::new();
    for entry in fs::read_dir(generated.join("data/minecraft/enchantment"))? {
        let path = entry?.path();
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            let mut def = read_json(&path)?;
            if let Some(props) = def.as_object_mut() {
                props.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "supported_items"
                            | "exclusive_set"
                            | "max_level"
                            | "weight"
                            | "min_cost"
                            | "max_cost"
                    )
                });
            }
            enchantments.insert(format!("minecraft:{stem}"), def);
        }
    }
    obj.insert("enchantments".into(), Value::Object(enchantments));

    let mut recipes = Map::new();
    let dir = generated.join("data").join("minecraft").join("recipe");
    let mut files = Vec::new();
    collect_files(&dir, &mut files)?;
    files.sort();
    for path in files {
        let recipe = read_json(&path)?;
        if RECIPE_TYPES.contains(&recipe["type"].as_str().unwrap_or("")) {
            let name = path.strip_prefix(&dir)?.with_extension("");
            let name = name.to_string_lossy().replace('\\', "/");
            recipes.insert(format!("minecraft:{name}"), recipe);
        }
    }
    obj.insert("recipes".into(), Value::Object(recipes));
    Ok(out)
}
