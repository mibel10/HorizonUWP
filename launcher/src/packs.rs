//! An instance's resource packs and shader packs, as the game finds and picks them.
//!
//! - Resource packs: `resourcepacks/` in the game folder, each a `.zip` or a folder with a
//!   `pack.mcmeta`. The ones turned on are `options.txt`'s `resourcePacks` list (vanilla's
//!   format, `"file/<name>"`, the bottom first), so the game's Resource Packs screen shows the
//!   same choice. A pack turned on here goes on top, as the screen puts a newly picked one.
//! - Shader packs: `shaderpacks/`, Horizon's own (a folder with `horizon-shaders.toml`, or a
//!   `.hshader`) and those in the `shaders/` format (a `.zip`, or a folder with `shaders/`), as
//!   the game's Shader Packs page lists them (`shader_pack_list`). One at most is on:
//!   `pickedShaderPack` in `horizon-graphics.txt`.
//!
//! Every other line of both files is written back as it was.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const OPTIONS: &str = "options.txt";
const GRAPHICS: &str = "horizon-graphics.txt";
const SHADER_MANIFEST: &str = "horizon-shaders.toml";
const SHADER_PACKAGE: &str = "hshader";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Resource,
    Shader,
}

impl Kind {
    pub fn folder(self) -> &'static str {
        match self {
            Kind::Resource => "resourcepacks",
            Kind::Shader => "shaderpacks",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pack {
    pub kind: Kind,
    /// Its file or folder name in the pack folder: the id commands take.
    pub file: String,
    pub path: PathBuf,
    /// A Horizon shader pack's own name, else the file's.
    pub title: String,
    /// `pack.mcmeta`'s description as plain text; a shader pack's format.
    pub description: String,
    /// `pack.png`, a resource pack's picture.
    pub icon: Option<Vec<u8>>,
    pub enabled: bool,
}

fn shader_key(path: &Path) -> Option<String> {
    if !horizon_shader_api::package::is_pack(path) {
        return None;
    }
    let manifest = horizon_shader_api::Pack::read_manifest(path).ok()?;
    Some(format!("horizon:{}", manifest.id))
}

fn migrate_shader_values(home: &Path, pack: &Path, key: &str) -> std::io::Result<()> {
    let Some(id) = key.strip_prefix("horizon:") else {
        return Ok(());
    };
    let dir = home.join(Kind::Shader.folder());
    let target = dir.join(".horizon-options").join(format!("{id}.txt"));
    if target.exists() {
        return Ok(());
    }
    let previous = line_value(
        &fs::read_to_string(home.join(GRAPHICS)).unwrap_or_default(),
        "pickedShaderPack",
    )
    .filter(|picked| {
        !picked.starts_with("horizon:")
            && (shader_key(&dir.join(picked)).as_deref() == Some(key)
                || (!dir.join(picked).exists()
                    && picked
                        .strip_prefix(&format!("{id}-"))
                        .is_some_and(|version| {
                            version.len() > ".hshader".len() && version.ends_with(".hshader")
                        })))
    });
    // Changing the selection would discard the old filename needed to import its sidecar.
    for source in previous
        .map(|name| dir.join(name))
        .into_iter()
        .chain(std::iter::once(pack.to_path_buf()))
    {
        let mut sidecar = source.into_os_string();
        sidecar.push(".txt");
        let mut source = match fs::File::open(sidecar) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        fs::create_dir_all(target.parent().unwrap())?;
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
            Err(e) => return Err(e),
        };
        std::io::copy(&mut source, &mut file)?;
        return Ok(());
    }
    Ok(())
}

/// The packs of `kind` in the game folder `home`, by name: turning one on or off leaves it where
/// it is.
pub fn list(home: &Path, kind: Kind) -> Vec<Pack> {
    let on = enabled(home, kind);
    let mut packs: Vec<Pack> = fs::read_dir(home.join(kind.folder()))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| read(&e.path(), kind, &on))
        .collect();
    packs.sort_by(|a, b| a.file.cmp(&b.file));
    let mut keys = std::collections::HashSet::new();
    packs.retain(|p| {
        kind != Kind::Shader || keys.insert(shader_key(&p.path).unwrap_or_else(|| p.file.clone()))
    });
    packs.sort_by_key(|p| p.title.to_lowercase());
    packs
}

/// The file names turned on, bottom first.
fn enabled(home: &Path, kind: Kind) -> Vec<String> {
    match kind {
        Kind::Resource => option_list(&fs::read_to_string(home.join(OPTIONS)).unwrap_or_default())
            .into_iter()
            .filter_map(|id| id.strip_prefix("file/").map(str::to_string))
            .collect(),
        Kind::Shader => {
            let picked = line_value(
                &fs::read_to_string(home.join(GRAPHICS)).unwrap_or_default(),
                "pickedShaderPack",
            )
            .filter(|v| !v.is_empty());
            let dir = home.join(Kind::Shader.folder());
            picked
                .map(|p| {
                    shader_key(&dir.join(&p))
                        .or_else(|| {
                            if dir.join(&p).exists() {
                                return None;
                            }
                            let stem = p.strip_suffix(".hshader")?;
                            let mut paths: Vec<_> = fs::read_dir(&dir)
                                .ok()?
                                .flatten()
                                .map(|e| e.path())
                                .collect();
                            paths.sort();
                            paths
                                .iter()
                                .filter_map(|path| shader_key(path))
                                .find(|key| {
                                    stem.strip_prefix(key.strip_prefix("horizon:").unwrap())
                                        .is_some_and(|v| v.starts_with('-') && v.len() > 1)
                                })
                        })
                        .unwrap_or(p)
                })
                .into_iter()
                .collect()
        }
    }
}

fn read(path: &Path, kind: Kind, on: &[String]) -> Option<Pack> {
    let file = path.file_name()?.to_str()?.to_string();
    if file.starts_with('.') {
        return None;
    }
    let ext =
        |x: &str| path.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case(x));
    let (title, description, icon) = match kind {
        Kind::Resource => {
            let meta = entry(path, "pack.mcmeta")?;
            let meta: serde_json::Value = serde_json::from_slice(&meta).ok()?;
            (
                file.clone(),
                plain(&meta["pack"]["description"]),
                entry(path, "pack.png"),
            )
        }
        Kind::Shader if path.join(SHADER_MANIFEST).is_file() || ext(SHADER_PACKAGE) => {
            let name = entry(path, SHADER_MANIFEST)
                .and_then(|t| toml::from_slice::<toml::Table>(&t).ok())
                .and_then(|t| t.get("name")?.as_str().map(str::to_string));
            (
                name.unwrap_or_else(|| file.clone()),
                "Horizon shader pack".into(),
                entry(path, "pack.png"),
            )
        }
        Kind::Shader if ext("zip") || path.join("shaders").is_dir() => (
            file.clone(),
            "shaders/ format".into(),
            entry(path, "pack.png"),
        ),
        Kind::Shader => return None,
    };
    Some(Pack {
        kind,
        enabled: on.contains(&file)
            || (kind == Kind::Shader && shader_key(path).is_some_and(|k| on.contains(&k))),
        path: path.to_path_buf(),
        file,
        title,
        description,
        icon,
    })
}

/// A file at the root of a pack folder or zip, at most 4 MB.
pub(crate) fn entry(path: &Path, name: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    if path.is_dir() {
        fs::File::open(path.join(name))
            .ok()?
            .take(4 << 20)
            .read_to_end(&mut out)
            .ok()?;
    } else {
        let mut zip = zip::ZipArchive::new(fs::File::open(path).ok()?).ok()?;
        let entry = zip.by_name(name).ok()?;
        entry.take(4 << 20).read_to_end(&mut out).ok()?;
    }
    Some(out)
}

/// A text component as plain text: its strings, without `§` formatting codes.
pub(crate) fn plain(component: &serde_json::Value) -> String {
    fn walk(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => out.push_str(s),
            serde_json::Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            serde_json::Value::Object(o) => {
                if let Some(t) = o.get("text").or_else(|| o.get("translate")) {
                    walk(t, out);
                }
                if let Some(extra) = o.get("extra") {
                    walk(extra, out);
                }
            }
            _ => {}
        }
    }
    let mut raw = String::new();
    walk(component, &mut raw);
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '§' => {
                chars.next();
            }
            '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// `key:value` in a `key:value` per line file.
fn line_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .map(str::to_string)
}

/// `resourcePacks:["vanilla","file/x.zip"]` in options.txt.
fn option_list(options: &str) -> Vec<String> {
    line_value(options, "resourcePacks")
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

/// Sets `key:value` in the file, or adds the line; every other line stays.
fn set_line(path: &Path, key: &str, value: &str) -> Result<(), String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut found = false;
    let mut out: Vec<String> = text
        .lines()
        .map(
            |l| match l.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
                Some(_) if !found => {
                    found = true;
                    format!("{key}:{value}")
                }
                _ => l.to_string(),
            },
        )
        .collect();
    if !found {
        out.push(format!("{key}:{value}"));
    }
    let mut text = out.join("\n");
    text.push('\n');
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Turns a pack on or off. A resource pack turned on goes on top; a shader pack turned on
/// replaces the one that was.
pub fn set_enabled(home: &Path, pack: &Pack, on: bool) -> Result<(), String> {
    match pack.kind {
        Kind::Resource => {
            let options = home.join(OPTIONS);
            let text = fs::read_to_string(&options).unwrap_or_default();
            let id = format!("file/{}", pack.file);
            let mut list = option_list(&text);
            list.retain(|i| *i != id);
            if list.is_empty() {
                list.push("vanilla".into());
            }
            if on {
                list.push(id.clone());
            } else {
                // The game's "use it anyway" answer goes with it.
                let mut incompatible: Vec<String> = line_value(&text, "incompatibleResourcePacks")
                    .and_then(|v| serde_json::from_str(&v).ok())
                    .unwrap_or_default();
                if incompatible.contains(&id) {
                    incompatible.retain(|i| *i != id);
                    let value = serde_json::to_string(&incompatible).unwrap();
                    set_line(&options, "incompatibleResourcePacks", &value)?;
                }
            }
            set_line(
                &options,
                "resourcePacks",
                &serde_json::to_string(&list).unwrap(),
            )
        }
        Kind::Shader => {
            if let Some(previous) = line_value(
                &fs::read_to_string(home.join(GRAPHICS)).unwrap_or_default(),
                "pickedShaderPack",
            )
            .filter(|p| !p.is_empty() && !p.starts_with("horizon:"))
            {
                if let Some(key) = enabled(home, Kind::Shader).first() {
                    let path = home.join(Kind::Shader.folder()).join(previous);
                    migrate_shader_values(home, &path, key).map_err(|e| e.to_string())?;
                }
            }
            let key = shader_key(&pack.path).unwrap_or_else(|| pack.file.clone());
            migrate_shader_values(home, &pack.path, &key).map_err(|e| e.to_string())?;
            let value = if on { key.as_str() } else { "" };
            set_line(&home.join(GRAPHICS), "pickedShaderPack", value)
        }
    }
}

/// The pack a command names: its file name, or its title (any case).
pub fn find(home: &Path, kind: Kind, query: &str) -> Result<Pack, String> {
    let all = list(home, kind);
    all.iter()
        .find(|p| p.file == query)
        .or_else(|| all.iter().find(|p| p.title.eq_ignore_ascii_case(query)))
        .cloned()
        .ok_or_else(|| format!("No pack {query} in {}", home.join(kind.folder()).display()))
}

/// A graphics preset the launcher offers on the Packs tab: maximum FPS, balanced, or maximum
/// quality. The values mirror the game's own `apply_preset` (`horizon-client-render`'s
/// `graphics.rs`): vanilla's options in `options.txt` (where `graphicsPreset` ends up
/// `"custom"`, as the game leaves it after applying a preset) and Horizon's own keys in
/// `horizon-graphics.txt`, `preset:` included. No new key is invented: every line written
/// here is one the game already reads and writes, and [`set_line`] leaves the rest alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsPreset {
    Performance,
    Balanced,
    MaximumQuality,
}

impl GraphicsPreset {
    pub const ALL: [GraphicsPreset; 3] = [
        GraphicsPreset::Performance,
        GraphicsPreset::Balanced,
        GraphicsPreset::MaximumQuality,
    ];

    /// The `preset:` value in `horizon-graphics.txt`.
    pub fn name(self) -> &'static str {
        match self {
            GraphicsPreset::Performance => "performance",
            GraphicsPreset::Balanced => "balanced",
            GraphicsPreset::MaximumQuality => "ultra",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }

    /// The `options.txt` lines of this preset, in the file's own stored form (named
    /// values quoted, as `renderClouds:"fast"` is written).
    pub fn options(self) -> Vec<(&'static str, String)> {
        let (rd, sim, clouds, particles, shadows, blend, mipmaps, entity, leaves, weather) =
            match self {
                GraphicsPreset::Performance => (8, 6, "\"false\"", 2, false, 0, 0, "0.5", false, 3),
                GraphicsPreset::Balanced => (12, 8, "\"fast\"", 1, true, 1, 2, "0.75", true, 5),
                GraphicsPreset::MaximumQuality => {
                    (24, 12, "\"true\"", 0, true, 3, 4, "1.5", true, 10)
                }
            };
        vec![
            ("renderDistance", rd.to_string()),
            ("simulationDistance", sim.to_string()),
            ("renderClouds", clouds.into()),
            ("particles", particles.to_string()),
            ("entityShadows", shadows.to_string()),
            ("biomeBlendRadius", blend.to_string()),
            ("mipmapLevels", mipmaps.to_string()),
            ("entityDistanceScaling", entity.into()),
            ("cutoutLeaves", leaves.to_string()),
            ("weatherRadius", weather.to_string()),
            ("graphicsPreset", "\"custom\"".into()),
        ]
    }

    /// The `horizon-graphics.txt` lines of this preset: the preset itself, then the keys
    /// the game sets with it. `pickedShaderPack` is not one of them; the chosen shader
    /// pack stays as it was.
    pub fn graphics(self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("preset", self.name()),
            ("caveCulling", "true"),
            ("animatedTextures", "true"),
            ("chunkUpdates", "0"),
            ("uploadBudgetKiB", "0"),
            ("sky", "true"),
            ("fog", "true"),
            ("weather", "true"),
        ]
    }

    /// Writes this preset's lines into a game folder's `options.txt` and
    /// `horizon-graphics.txt`, creating either file if the instance has none yet and
    /// leaving every other line as it was.
    pub fn apply(self, home: &Path) -> Result<(), String> {
        let options = home.join(OPTIONS);
        for (key, value) in self.options() {
            set_line(&options, key, &value)?;
        }
        let graphics = home.join(GRAPHICS);
        for (key, value) in self.graphics() {
            set_line(&graphics, key, value)?;
        }
        Ok(())
    }
}

/// The preset `home`'s `horizon-graphics.txt` names, if it is one of [`GraphicsPreset::ALL`]
/// (`custom` or a missing file: none).
pub fn current_preset(home: &Path) -> Option<GraphicsPreset> {
    let text = fs::read_to_string(home.join(GRAPHICS)).ok()?;
    GraphicsPreset::from_name(&line_value(&text, "preset")?)
}

/// What a dropped or picked file is: a resource pack (a zip with `pack.mcmeta`), a Horizon
/// shader pack (`.hshader`), or a shader pack in the `shaders/` format (a zip with `shaders/`).
pub fn kind_of(file: &Path) -> Result<Kind, String> {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = file
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_deref() {
        Some(SHADER_PACKAGE) => return Ok(Kind::Shader),
        Some("zip") => {}
        _ => {
            return Err(format!(
                "{name} is not a pack: packs are .zip or .hshader files."
            ))
        }
    }
    let zip = fs::File::open(file)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok())
        .ok_or_else(|| format!("{name} is not a zip file that can be read."))?;
    if zip.index_for_name("pack.mcmeta").is_some() {
        Ok(Kind::Resource)
    } else if zip
        .file_names()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{name} has an entry whose name can't be read: {e}"))?
        .iter()
        .any(|n| n.starts_with("shaders/"))
    {
        Ok(Kind::Shader)
    } else {
        Err(format!(
            "{name} has neither a pack.mcmeta (a resource pack) nor a shaders folder (a shader pack)."
        ))
    }
}

/// Copies a pack file into the right folder of `home`, under a name not taken yet. Returns it,
/// turned off.
pub fn add(home: &Path, file: &Path) -> Result<Pack, String> {
    let kind = kind_of(file)?;
    let dir = home.join(kind.folder());
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = file.file_name().ok_or("A pack file has a name")?;
    let stem = Path::new(name)
        .file_stem()
        .unwrap_or(name)
        .to_string_lossy();
    let ext = Path::new(name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let target = (1..)
        .map(|n| match n {
            1 => dir.join(name),
            n => dir.join(format!("{stem} ({n}){ext}")),
        })
        .find(|p| !p.exists())
        .unwrap();
    fs::copy(file, &target).map_err(|e| format!("Could not copy {}: {e}", file.display()))?;
    read(&target, kind, &[])
        .ok_or_else(|| format!("{} is not a pack the game reads", target.display()))
}

/// Turns the pack off and moves it to the system's trash.
pub fn remove(home: &Path, pack: &Pack) -> Result<(), String> {
    if pack.enabled {
        set_enabled(home, pack, false)?;
    }
    crate::desktop_seams::to_trash(&pack.path)
        .map_err(|e| format!("Could not move {} to the trash: {e}", pack.file))
}

#[cfg(test)]
#[path = "packs/tests.rs"]
mod tests;

#[cfg(test)]
mod preset_tests {
    use super::*;
    use std::io::Write;

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "horizon-launcher-packs-preset-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn value<'a>(pairs: &'a [(&'static str, String)], key: &str) -> &'a str {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
            .unwrap()
    }

    #[test]
    fn each_preset_carries_the_games_own_values() {
        let perf = GraphicsPreset::Performance.options();
        assert_eq!(GraphicsPreset::Performance.name(), "performance");
        assert_eq!(value(&perf, "renderDistance"), "8");
        assert_eq!(value(&perf, "simulationDistance"), "6");
        assert_eq!(value(&perf, "renderClouds"), "\"false\"");
        assert_eq!(value(&perf, "particles"), "2");
        assert_eq!(value(&perf, "entityShadows"), "false");
        assert_eq!(value(&perf, "biomeBlendRadius"), "0");
        assert_eq!(value(&perf, "mipmapLevels"), "0");
        assert_eq!(value(&perf, "entityDistanceScaling"), "0.5");
        assert_eq!(value(&perf, "cutoutLeaves"), "false");
        assert_eq!(value(&perf, "weatherRadius"), "3");
        assert_eq!(value(&perf, "graphicsPreset"), "\"custom\"");

        let balanced = GraphicsPreset::Balanced.options();
        assert_eq!(GraphicsPreset::Balanced.name(), "balanced");
        assert_eq!(value(&balanced, "renderDistance"), "12");
        assert_eq!(value(&balanced, "simulationDistance"), "8");
        assert_eq!(value(&balanced, "renderClouds"), "\"fast\"");
        assert_eq!(value(&balanced, "particles"), "1");
        assert_eq!(value(&balanced, "entityDistanceScaling"), "0.75");
        assert_eq!(value(&balanced, "mipmapLevels"), "2");
        assert_eq!(value(&balanced, "weatherRadius"), "5");

        let max = GraphicsPreset::MaximumQuality.options();
        assert_eq!(GraphicsPreset::MaximumQuality.name(), "ultra");
        assert_eq!(value(&max, "renderDistance"), "24");
        assert_eq!(value(&max, "simulationDistance"), "12");
        assert_eq!(value(&max, "renderClouds"), "\"true\"");
        assert_eq!(value(&max, "particles"), "0");
        assert_eq!(value(&max, "entityShadows"), "true");
        assert_eq!(value(&max, "biomeBlendRadius"), "3");
        assert_eq!(value(&max, "mipmapLevels"), "4");
        assert_eq!(value(&max, "entityDistanceScaling"), "1.5");
        assert_eq!(value(&max, "weatherRadius"), "10");

        for preset in GraphicsPreset::ALL {
            let graphics = preset.graphics();
            assert_eq!(graphics[0], ("preset", preset.name()));
            assert!(graphics.contains(&("caveCulling", "true")));
            assert!(!graphics.iter().any(|(k, _)| *k == "pickedShaderPack"));
        }
    }

    #[test]
    fn applying_a_preset_writes_both_files_and_keeps_the_other_lines() {
        let home = scratch("apply");
        fs::write(
            home.join("options.txt"),
            "version:4786\nresourcePacks:[\"vanilla\"]\nlang:fr_ch\nrenderDistance:16\n",
        )
        .unwrap();
        fs::write(
            home.join("horizon-graphics.txt"),
            "preset:custom\npickedShaderPack:Classic.zip\nfxaa:true\n",
        )
        .unwrap();
        assert_eq!(current_preset(&home), None);

        GraphicsPreset::Performance.apply(&home).unwrap();
        let options = fs::read_to_string(home.join("options.txt")).unwrap();
        assert!(options.contains("resourcePacks:[\"vanilla\"]\n"));
        assert!(options.contains("lang:fr_ch\n"));
        assert!(options.contains("renderDistance:8\n"));
        assert!(!options.contains("renderDistance:16"));
        assert!(options.contains("renderClouds:\"false\"\n"));
        assert!(options.contains("graphicsPreset:\"custom\"\n"));
        let graphics = fs::read_to_string(home.join("horizon-graphics.txt")).unwrap();
        assert!(graphics.contains("preset:performance\n"));
        assert!(graphics.contains("pickedShaderPack:Classic.zip\n"));
        assert!(graphics.contains("fxaa:true\n"));
        assert_eq!(current_preset(&home), Some(GraphicsPreset::Performance));

        GraphicsPreset::Balanced.apply(&home).unwrap();
        assert_eq!(current_preset(&home), Some(GraphicsPreset::Balanced));
        let options = fs::read_to_string(home.join("options.txt")).unwrap();
        assert!(options.contains("renderDistance:12\n"));
        assert!(options.contains("renderClouds:\"fast\"\n"));

        // A fresh instance has neither file yet.
        let fresh = scratch("fresh");
        assert_eq!(current_preset(&fresh), None);
        GraphicsPreset::MaximumQuality.apply(&fresh).unwrap();
        assert_eq!(current_preset(&fresh), Some(GraphicsPreset::MaximumQuality));
        assert!(fs::read_to_string(fresh.join("options.txt"))
            .unwrap()
            .contains("renderDistance:24\n"));
        fs::remove_dir_all(&home).unwrap();
        fs::remove_dir_all(&fresh).unwrap();
    }

    #[test]
    fn an_icon_comes_from_pack_png_in_a_folder_or_zip_shader_pack() {
        let home = scratch("icon");
        let sp = home.join("shaderpacks/Classic.zip");
        fs::create_dir_all(sp.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(fs::File::create(&sp).unwrap());
        zip.start_file(
            "shaders/final.fsh",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"").unwrap();
        zip.start_file("pack.png", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"shader-png").unwrap();
        zip.finish().unwrap();
        let listed = list(&home, Kind::Shader);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].icon.as_deref(), Some(&b"shader-png"[..]));

        // A folder pack without pack.png has no icon.
        let rp = home.join("resourcepacks/Folder Pack");
        fs::create_dir_all(&rp).unwrap();
        fs::write(
            rp.join("pack.mcmeta"),
            br#"{"pack":{"description":"Mine"}}"#,
        )
        .unwrap();
        let listed = list(&home, Kind::Resource);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].icon, None);
        fs::remove_dir_all(&home).unwrap();
    }
}
