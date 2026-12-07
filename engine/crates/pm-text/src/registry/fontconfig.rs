use super::{
    FaceSource, FallbackManifest, FamilyInfo, MANIFEST_SAMPLES, ManifestFace, ProjectDescriptors,
    ProjectStyle, ScriptFallback, StyleInfo, content_key, select_face, source_key, web_synthesis,
};
use crate::font::{FaceFacts, FaceId, FaceInfo, FontBytes, FontDesc, FontResolver, WebDescriptors};
use fontdb::{Family, Query, Stretch, Style, Weight};
use read_fonts::TableProvider;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const NORMAL_WEIGHT: u16 = 400;

struct Face {
    info: FaceInfo,
    family: String,
}

struct ProjectFace {
    family: String,
    descriptors: ProjectDescriptors,
    data: FontBytes,
    blob: String,
    postscript_name: String,
    style_name: String,
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("the data is not a font fontconfig and the web font sanitizer accept")]
    NotAFont,
    #[error("unknown face {0}")]
    UnknownFace(u32),
    #[error("unknown font blob {0}")]
    UnknownBlob(String),
    #[error("font blob {blob} has no face {index}: {source}")]
    Subset {
        blob: String,
        index: u32,
        source: read_fonts::ReadError,
    },
}

pub struct FontconfigRegistry {
    db: fontdb::Database,
    faces: Vec<Face>,
    by_key: HashMap<String, FaceId>,
    unavailable: HashSet<String>,
    family_cache: HashMap<(String, u32, bool, u32), Option<FaceId>>,
    files: HashMap<PathBuf, (FontBytes, String)>,
    blobs: HashMap<String, FontBytes>,
    variable: HashMap<String, Option<FaceId>>,
    project: Vec<ProjectFace>,
    sources: HashMap<String, (FontBytes, String)>,
    subsets: HashMap<(String, u32), Arc<Vec<u8>>>,
    manifests: HashMap<String, FallbackManifest>,
    coverage: HashMap<String, bool>,
    generation: u64,
    system_epoch: u64,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FontMemoryUsage {
    pub files: usize,
    pub file_bytes: u64,
    pub table_fonts: usize,
    pub table_font_bytes: u64,
    pub blobs: usize,
    pub blob_bytes: u64,
    pub sources: usize,
    pub source_bytes: u64,
    pub project_faces: usize,
    pub project_face_bytes: u64,
    pub faces: usize,
    pub face_bytes: u64,
    pub subsets: usize,
    pub subset_bytes: u64,
    pub unique_full_bytes: u64,
    pub total_unique_payload_bytes: u64,
}

fn unique_font_bytes<'a>(fonts: impl IntoIterator<Item = &'a FontBytes>) -> u64 {
    let mut seen = HashSet::new();
    fonts
        .into_iter()
        .filter(|data| seen.insert(data.id()))
        .map(|data| data.as_slice().len() as u64)
        .sum()
}

fn load_database() -> fontdb::Database {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    for path in crate::system_fonts::process_registered_files() {
        let _ = db.load_font_file(path);
    }
    use_installed_generics(&mut db);
    db
}

/// fontdb's generic families default to Arial, Times New Roman and Courier
/// New, which a Linux system may not have: each generic becomes the family
/// fontconfig picks for it, else the first installed of the usual ones.
fn use_installed_generics(db: &mut fontdb::Database) {
    use fontdb::Family;
    let installed = |db: &fontdb::Database, name: &str| {
        db.faces().any(|face| face.families.iter().any(|(n, _)| n == name))
    };
    let matched = |generic: &str| {
        std::process::Command::new("fc-match")
            .args(["-f", "%{family[0]}", generic])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
    };
    let generics: [(Family<'_>, &str, &[&str]); 3] = [
        (
            Family::SansSerif,
            "sans-serif",
            &["Liberation Sans", "DejaVu Sans", "Noto Sans", "Cantarell", "Ubuntu"],
        ),
        (
            Family::Serif,
            "serif",
            &["Liberation Serif", "DejaVu Serif", "Noto Serif"],
        ),
        (
            Family::Monospace,
            "monospace",
            &["Liberation Mono", "DejaVu Sans Mono", "Noto Sans Mono", "Ubuntu Mono"],
        ),
    ];
    for (generic, name, usual) in generics {
        if installed(db, db.family_name(&generic)) {
            continue;
        }
        let Some(family) = matched(name)
            .filter(|f| installed(db, f))
            .or_else(|| usual.iter().find(|f| installed(db, f)).map(|f| f.to_string()))
        else {
            continue;
        };
        match generic {
            Family::SansSerif => db.set_sans_serif_family(family),
            Family::Serif => db.set_serif_family(family),
            _ => db.set_monospace_family(family),
        }
    }
}

impl FontconfigRegistry {
    pub fn new() -> Self {
        Self::try_new().expect("FontconfigRegistry must be creatable")
    }

    pub fn try_new() -> Option<Self> {
        crate::system_fonts::watch();
        Some(FontconfigRegistry {
            db: load_database(),
            faces: Vec::new(),
            by_key: HashMap::new(),
            unavailable: HashSet::new(),
            family_cache: HashMap::new(),
            files: HashMap::new(),
            blobs: HashMap::new(),
            variable: HashMap::new(),
            project: Vec::new(),
            sources: HashMap::new(),
            subsets: HashMap::new(),
            manifests: HashMap::new(),
            coverage: HashMap::new(),
            generation: 0,
            system_epoch: crate::system_fonts::epoch(),
        })
    }

    pub fn files_read(&self) -> Vec<(PathBuf, u64)> {
        let mut out: Vec<(PathBuf, u64)> = self
            .files
            .iter()
            .map(|(p, (d, _))| (p.clone(), d.as_slice().len() as u64))
            .collect();
        out.sort();
        out
    }

    pub fn memory_usage(&self) -> FontMemoryUsage {
        let mut usage = FontMemoryUsage {
            files: self.files.len(),
            blobs: self.blobs.len(),
            sources: self.sources.len(),
            project_faces: self.project.len(),
            faces: self.faces.len(),
            subsets: self.subsets.len(),
            ..FontMemoryUsage::default()
        };
        let bytes = |data: &FontBytes| data.as_slice().len() as u64;
        usage.file_bytes = self.files.values().map(|(data, _)| bytes(data)).sum();
        usage.blob_bytes = self.blobs.values().map(bytes).sum();
        usage.source_bytes = self.sources.values().map(|(data, _)| bytes(data)).sum();
        usage.project_face_bytes = self.project.iter().map(|face| bytes(&face.data)).sum();
        usage.face_bytes = self.faces.iter().map(|face| bytes(&face.info.data)).sum();
        usage.subset_bytes = self.subsets.values().map(|bytes| bytes.len() as u64).sum();
        usage.unique_full_bytes = unique_font_bytes(
            self.files
                .values()
                .map(|(data, _)| data)
                .chain(self.blobs.values())
                .chain(self.sources.values().map(|(data, _)| data))
                .chain(self.project.iter().map(|face| &face.data))
                .chain(self.faces.iter().map(|face| &face.info.data)),
        );
        usage.total_unique_payload_bytes = usage.unique_full_bytes + usage.subset_bytes;
        usage
    }

    pub fn faces(&self) -> impl Iterator<Item = (FaceId, &FaceInfo)> {
        self.faces
            .iter()
            .enumerate()
            .map(|(i, f)| (i as FaceId, &f.info))
    }

    pub fn generation(&self) -> u64 {
        self.generation.wrapping_add(crate::system_fonts::epoch())
    }

    fn sync_system(&mut self) {
        let epoch = crate::system_fonts::epoch();
        if epoch == self.system_epoch {
            return;
        }
        self.system_epoch = epoch;
        self.db = load_database();
        self.by_key.clear();
        self.unavailable.clear();
        self.family_cache.clear();
        self.files.clear();
        self.variable.clear();
        self.manifests.clear();
        self.coverage.clear();
    }

    pub fn add_project_font(
        &mut self,
        family: &str,
        data: &[u8],
        index: u32,
        descriptors: ProjectDescriptors,
    ) -> Result<(), RegistryError> {
        let (data, blob) = sanitized_web_font(data, index)?;
        let postscript_name = name_string(data.as_slice(), 0, 6).unwrap_or_default();
        let style_name = name_string(data.as_slice(), 0, 2)
            .or_else(|| name_string(data.as_slice(), 0, 17))
            .unwrap_or_else(|| "Regular".into());
        self.sources
            .insert(family.to_string(), (data.clone(), blob.clone()));
        self.blobs.insert(blob.clone(), data.clone());
        self.project.push(ProjectFace {
            family: family.to_string(),
            descriptors,
            data,
            blob,
            postscript_name,
            style_name,
        });
        self.changed();
        Ok(())
    }

    pub fn set_font_source(&mut self, family: &str, data: &[u8]) -> Result<(), RegistryError> {
        let (data, blob) = sanitized_web_font(data, 0)?;
        self.blobs.insert(blob.clone(), data.clone());
        self.sources.insert(family.to_string(), (data, blob));
        self.changed();
        Ok(())
    }

    pub fn warm_fallback(&self, face: FaceId) {
        let _ = face;
    }

    pub fn clear_project_fonts(&mut self) {
        self.project.clear();
        self.sources.clear();
        self.changed();
    }

    fn changed(&mut self) {
        self.variable.clear();
        self.generation += 1;
    }

    fn project_face(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        let candidates: Vec<usize> = (0..self.project.len())
            .filter(|&i| self.project[i].family.eq_ignore_ascii_case(family))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let descriptors: Vec<ProjectDescriptors> = candidates
            .iter()
            .rev()
            .map(|&i| self.project[i].descriptors)
            .collect();
        let chosen = candidates[candidates.len() - 1 - select_face(&descriptors, desc)?];
        let (bold, italic) = web_synthesis(&self.project[chosen].descriptors, desc);
        let p = &self.project[chosen];
        let (data, blob, web, ps, family) = (
            p.data.clone(),
            p.blob.clone(),
            p.descriptors.web(),
            p.postscript_name.clone(),
            p.family.clone(),
        );
        Some(self.intern_parts(
            data,
            0,
            blob,
            ps,
            family,
            Vec::new(),
            bold,
            italic,
            true,
            Some(web),
        ))
    }

    pub fn family_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for face in self.db.faces() {
            for (family, _) in &face.families {
                if seen.insert(family.to_lowercase()) {
                    out.push(family.clone());
                }
            }
        }
        for p in &self.project {
            if seen.insert(p.family.to_lowercase()) {
                out.push(p.family.clone());
            }
        }
        out
    }

    pub fn family_info(&mut self, family: &str) -> Option<FamilyInfo> {
        self.sync_system();
        let project: Vec<StyleInfo> = self
            .project
            .iter()
            .filter(|p| p.family.eq_ignore_ascii_case(family))
            .map(|p| StyleInfo {
                name: p.style_name.clone(),
                postscript_name: p.postscript_name.clone(),
                weight: p.descriptors.weight.0,
                italic: p.descriptors.style != ProjectStyle::Normal,
            })
            .collect();
        if !project.is_empty() {
            let variable = self
                .project
                .iter()
                .filter(|p| p.family.eq_ignore_ascii_case(family))
                .any(|p| !crate::font::axes(p.data.as_slice(), 0).is_empty());
            return Some(FamilyInfo {
                name: family.to_string(),
                styles: project,
                variable,
                project: true,
            });
        }
        let mut styles: Vec<StyleInfo> = self
            .db
            .faces()
            .filter(|face| face_matches_family(face, family))
            .map(|face| StyleInfo {
                name: style_name(face),
                postscript_name: face.post_script_name.clone(),
                weight: f32::from(face.weight.0),
                italic: face.style != Style::Normal,
            })
            .collect();
        if styles.is_empty() {
            return None;
        }
        styles.sort_by(|a, b| {
            a.weight
                .total_cmp(&b.weight)
                .then(a.italic.cmp(&b.italic))
                .then(a.postscript_name.cmp(&b.postscript_name))
        });
        let variable = self
            .db
            .faces()
            .filter(|face| face_matches_family(face, family))
            .any(|face| {
                self.db
                    .with_face_data(face.id, |data, index| {
                        !crate::font::axes(data, index).is_empty()
                    })
                    .unwrap_or(false)
            });
        Some(FamilyInfo {
            name: family.to_string(),
            styles,
            variable,
            project: false,
        })
    }

    pub fn family_faces(&mut self, family: &str) -> Vec<FaceSource> {
        self.sync_system();
        let project: Vec<FaceSource> = self
            .project
            .iter()
            .filter(|p| p.family.eq_ignore_ascii_case(family))
            .map(|p| FaceSource {
                blob: p.blob.clone(),
                index: 0,
                postscript_name: p.postscript_name.clone(),
            })
            .collect();
        if !project.is_empty() {
            return project;
        }
        let ids: Vec<fontdb::ID> = self
            .db
            .faces()
            .filter(|face| face_matches_family(face, family))
            .map(|face| face.id)
            .collect();
        let mut out = Vec::new();
        for id in ids {
            let Some(info) = self.db.face(id).cloned() else {
                continue;
            };
            if let Some((_, index, blob)) = self.source_bytes(&info.source, info.index) {
                let source = FaceSource {
                    blob,
                    index,
                    postscript_name: info.post_script_name.clone(),
                };
                if !out
                    .iter()
                    .any(|f: &FaceSource| f.blob == source.blob && f.index == source.index)
                {
                    out.push(source);
                }
            }
        }
        out
    }

    pub fn fallback_manifest(&mut self, base_family: &str) -> FallbackManifest {
        self.sync_system();
        if let Some(m) = self.manifests.get(base_family) {
            return m.clone();
        }
        let manifest = self.build_fallback_manifest(base_family);
        self.manifests
            .insert(base_family.to_string(), manifest.clone());
        manifest
    }

    fn build_fallback_manifest(&mut self, base_family: &str) -> FallbackManifest {
        let mut manifest = FallbackManifest {
            base_family: base_family.to_string(),
            ..Default::default()
        };
        let mut bases = Vec::new();
        for weight in [400.0, 700.0] {
            let desc = FontDesc {
                weight,
                italic: false,
                size: 16.0,
            };
            if let Some(face) = self.get_font_data(base_family, &desc, true) {
                bases.push(face);
            }
        }
        bases.dedup();
        let Some(&primary) = bases.first() else {
            return manifest;
        };
        let mut faces: Vec<ManifestFace> = Vec::new();
        for base in &bases {
            push_manifest_face(self, &mut faces, *base, base_family);
        }
        for (script, language, sample) in MANIFEST_SAMPLES {
            let Some(ch) = sample.chars().next() else {
                continue;
            };
            let desc = FontDesc {
                weight: 400.0,
                italic: false,
                size: 16.0,
            };
            let face = if face_covers(&self.faces[primary as usize].info, ch as u32) {
                Some(primary)
            } else {
                self.alternate_for_char(&desc, ch as u32, primary, false)
            };
            let Some(face) = face else {
                continue;
            };
            let family = self.faces[face as usize].family.clone();
            if face != primary {
                push_manifest_face(self, &mut faces, face, &family);
            }
            let entry = ScriptFallback {
                script: script.to_string(),
                language: language.map(str::to_string),
                families: vec![family],
            };
            if let Some(existing) = manifest
                .scripts
                .iter_mut()
                .find(|e| e.script == entry.script && e.language == entry.language)
            {
                for family in entry.families {
                    if !existing.families.contains(&family) {
                        existing.families.push(family);
                    }
                }
            } else {
                manifest.scripts.push(entry);
            }
        }
        if let Some(emoji) = self.emoji_face(&FontDesc {
            weight: 400.0,
            italic: false,
            size: 16.0,
        }) {
            let family = self.faces[emoji as usize].family.clone();
            push_manifest_face(self, &mut faces, emoji, &family);
            manifest.emoji = Some(family);
        }
        manifest.last_resort = self
            .last_resort(&FontDesc {
                weight: 400.0,
                italic: false,
                size: 16.0,
            })
            .map(|face| self.faces[face as usize].family.clone());
        manifest.faces = faces;
        manifest
    }

    pub fn answer(
        &mut self,
        queries: &[crate::answers::Query],
    ) -> Result<crate::answers::Answers, RegistryError> {
        use crate::answers::Query;
        self.sync_system();
        for q in queries {
            if let Query::Fallback { primary: id, .. }
            | Query::EmAdvance { face: id, .. }
            | Query::SbixMetric { face: id, .. } = q
                && *id as usize >= self.faces.len()
            {
                return Err(RegistryError::UnknownFace(*id));
            }
        }
        Ok(crate::answers::answer_batch(self, queries))
    }

    pub fn blob(&self, key: &str) -> Option<FontBytes> {
        self.blobs.get(key).cloned()
    }

    pub fn subset(&mut self, key: &str, index: u32) -> Result<Arc<Vec<u8>>, RegistryError> {
        if let Some(s) = self.subsets.get(&(key.to_string(), index)) {
            return Ok(s.clone());
        }
        let data = self
            .blobs
            .get(key)
            .ok_or_else(|| RegistryError::UnknownBlob(key.to_string()))?;
        let (bytes, _) =
            crate::subset::metrics_subset(data.as_slice(), index).map_err(|source| {
                RegistryError::Subset {
                    blob: key.to_string(),
                    index,
                    source,
                }
            })?;
        let bytes = Arc::new(bytes);
        self.subsets.insert((key.to_string(), index), bytes.clone());
        Ok(bytes)
    }

    pub fn whole(&self, key: &str, index: u32) -> Result<Vec<u8>, RegistryError> {
        let data = self
            .blobs
            .get(key)
            .ok_or_else(|| RegistryError::UnknownBlob(key.to_string()))?;
        crate::subset::whole_face(data.as_slice(), index).map_err(|source| RegistryError::Subset {
            blob: key.to_string(),
            index,
            source,
        })
    }

    fn file_bytes(&mut self, path: &Path) -> Option<(FontBytes, String)> {
        if let Some(f) = self.files.get(path) {
            return Some(f.clone());
        }
        let meta = std::fs::metadata(path).ok()?;
        let version = crate::file_version::FileVersion::read(&meta);
        let changed = (version.changed.0 as u128) * 1_000_000_000 + version.changed.1 as u128;
        let key = source_key(
            &path.to_string_lossy(),
            version.len,
            (changed << 64) | u128::from(version.modified),
        );
        let data = if mappable_font_file(path, &meta) {
            let file = std::fs::File::open(path).ok()?;
            let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
            FontBytes::from_shared(Arc::new(MappedFont(map)))
        } else {
            font_file_snapshot(path, &meta)?
        };
        self.blobs.insert(key.clone(), data.clone());
        self.files
            .insert(path.to_path_buf(), (data.clone(), key.clone()));
        crate::system_fonts::note_read(path, version);
        Some((data, key))
    }

    fn source_bytes(
        &mut self,
        source: &fontdb::Source,
        index: u32,
    ) -> Option<(FontBytes, u32, String)> {
        match source {
            fontdb::Source::Binary(data) => {
                let bytes = FontBytes::from_shared(data.clone());
                let key = content_key(bytes.as_slice());
                self.blobs.insert(key.clone(), bytes.clone());
                Some((bytes, index, key))
            }
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                let (data, key) = self.file_bytes(path)?;
                Some((data, index, key))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn intern_parts(
        &mut self,
        data: FontBytes,
        index: u32,
        blob: String,
        postscript_name: String,
        family: String,
        coords: Vec<(u32, f32)>,
        synthetic_bold: bool,
        synthetic_italic: bool,
        custom: bool,
        web: Option<WebDescriptors>,
    ) -> FaceId {
        let typeface_key = format!(
            "{}|{:?}|{}:{}:{}",
            postscript_name, coords, blob, index, custom
        );
        let key = format!("{typeface_key}|{synthetic_bold}|{synthetic_italic}");
        if let Some(&id) = self.by_key.get(&key) {
            return id;
        }
        let facts = FaceFacts::of(data.as_slice(), index);
        let fallback_key = (!postscript_name.is_empty() && !postscript_name.starts_with('.'))
            .then(|| postscript_name.clone());
        let info = FaceInfo {
            data,
            index,
            blob,
            coords,
            synthetic_bold,
            synthetic_italic,
            custom,
            web,
            synthesized_hyphens: [None, None],
            postscript_name,
            typeface_key,
            fallback_key,
            facts,
        };
        let id = self.faces.len() as FaceId;
        self.faces.push(Face { info, family });
        self.by_key.insert(key, id);
        id
    }

    fn intern_db_face(&mut self, id: fontdb::ID, desc: &FontDesc) -> Option<FaceId> {
        let face = self.db.face(id)?.clone();
        let (data, index, blob) = self.source_bytes(&face.source, face.index)?;
        let coords = platform_variation_coords(data.as_slice(), index, desc);
        let family = face
            .families
            .first()
            .map(|f| f.0.clone())
            .unwrap_or_else(|| face.post_script_name.clone());
        let bold = desc.weight >= 600.0 && face.weight.0 < 600;
        let italic = desc.italic && face.style == Style::Normal;
        Some(self.intern_parts(
            data,
            index,
            blob,
            face.post_script_name,
            family,
            coords,
            bold,
            italic,
            false,
            None,
        ))
    }

    fn create_platform_data(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        if family.starts_with('.') {
            return None;
        }
        let id = self.query_family(family, desc)?;
        self.intern_db_face(id, desc)
    }

    fn get_font_data(
        &mut self,
        family: &str,
        desc: &FontDesc,
        allow_alternate: bool,
    ) -> Option<FaceId> {
        let key = (
            family.to_string(),
            desc.weight.to_bits(),
            desc.italic,
            desc.size.to_bits(),
        );
        if let Some(r) = self.family_cache.get(&key)
            && (r.is_some() || !allow_alternate)
        {
            return *r;
        }
        let mut result = self.create_platform_data(family, desc);
        self.family_cache.insert(key.clone(), result);
        if result.is_none()
            && allow_alternate
            && let Some(alt) = alternate_family(family)
        {
            result = self.get_font_data(alt, desc, false);
            if result.is_some() {
                self.family_cache.insert(key, result);
            }
        }
        result
    }

    fn query_family(&self, family: &str, desc: &FontDesc) -> Option<fontdb::ID> {
        let weight = Weight(desc.weight.round().clamp(100.0, 900.0) as u16);
        let style = if desc.italic {
            Style::Italic
        } else {
            Style::Normal
        };
        let query = |families: &[Family<'_>]| {
            self.db.query(&Query {
                families,
                weight,
                stretch: Stretch::Normal,
                style,
            })
        };
        if let Some(canonical) = self.canonical_family(family) {
            return query(&[Family::Name(canonical.as_str())]);
        }
        let lower = family.to_ascii_lowercase();
        let generic = match lower.as_str() {
            "system-ui" | "-apple-system" | "blinkmacsystemfont" | "sans-serif" | "arial"
            | "helvetica" => Some(Family::SansSerif),
            "serif" | "times" | "times new roman" => Some(Family::Serif),
            "monospace" | "courier" | "courier new" | "sf mono" | "ui-monospace" => {
                Some(Family::Monospace)
            }
            "cursive" | "apple chancery" => Some(Family::Cursive),
            "fantasy" | "papyrus" => Some(Family::Fantasy),
            _ => None,
        };
        if let Some(generic) = generic {
            return query(&[generic]);
        }
        let ps = self
            .db
            .faces()
            .find(|face| face.post_script_name.eq_ignore_ascii_case(family))?;
        let family = ps.families.first()?.0.clone();
        query(&[Family::Name(family.as_str())]).or(Some(ps.id))
    }

    fn canonical_family(&self, family: &str) -> Option<String> {
        self.db
            .faces()
            .flat_map(|face| face.families.iter().map(|f| f.0.as_str()))
            .find(|name| name.eq_ignore_ascii_case(family))
            .map(str::to_string)
    }

    fn installed_variable_source(&mut self, family: &str) -> Option<(FontBytes, String)> {
        for path in installed_family_files(family) {
            let Some((data, _)) = self.file_bytes(&path) else {
                continue;
            };
            let Ok(file) = read_fonts::FileRef::new(data.as_slice()) else {
                continue;
            };
            let Some(index) = file.fonts().enumerate().find_map(|(i, font)| {
                (font.is_ok() && !crate::font::axes(data.as_slice(), i as u32).is_empty())
                    .then_some(i as u32)
            }) else {
                continue;
            };
            return sanitized_web_font(data.as_slice(), index).ok();
        }
        None
    }

    fn db_face_covers(&mut self, id: fontdb::ID, ch: u32) -> bool {
        let Some(face) = self.db.face(id) else {
            return false;
        };
        let key = format!("{}:{}:{ch}", face.id, face.index);
        if let Some(answer) = self.coverage.get(&key) {
            return *answer;
        }
        let answer = self
            .db
            .with_face_data(id, |data, index| cmap_covers(data, index, ch))
            .unwrap_or(false);
        self.coverage.insert(key, answer);
        answer
    }

    fn alternate_for_char(
        &mut self,
        desc: &FontDesc,
        ch: u32,
        primary: FaceId,
        emoji: bool,
    ) -> Option<FaceId> {
        if (0xD800..=0xDFFF).contains(&ch) || ch > 0x10FFFF {
            return None;
        }
        let primary_key = self
            .faces
            .get(primary as usize)
            .map(|f| f.info.typeface_key.clone());
        let ids: Vec<fontdb::ID> = self.db.faces().map(|face| face.id).collect();
        let mut candidates: Vec<(fontdb::ID, i32)> = Vec::new();
        for id in ids {
            let Some(face) = self.db.face(id).cloned() else {
                continue;
            };
            if !self.db_face_covers(id, ch) {
                continue;
            }
            let is_emoji = face_is_emoji(&face);
            if emoji != is_emoji {
                continue;
            }
            let style_penalty = match (desc.italic, face.style) {
                (true, Style::Normal) => 1000,
                (false, Style::Normal) => 0,
                (false, _) => 500,
                (true, _) => 0,
            };
            let weight_penalty = (face.weight.0 as i32 - desc.weight.round() as i32).abs();
            candidates.push((id, style_penalty + weight_penalty));
        }
        candidates.sort_by_key(|(_, score)| *score);
        let (id, _) = candidates.into_iter().find(|(id, _)| {
            self.db
                .face(*id)
                .is_none_or(|f| Some(f.post_script_name.clone()) != primary_key)
        })?;
        self.intern_db_face(id, desc)
    }

    fn emoji_face(&mut self, desc: &FontDesc) -> Option<FaceId> {
        let id = self
            .db
            .faces()
            .find(|face| face_is_emoji(face))
            .map(|face| face.id)?;
        self.intern_db_face(id, desc)
    }
}

fn push_manifest_face(
    registry: &mut FontconfigRegistry,
    faces: &mut Vec<ManifestFace>,
    id: FaceId,
    family: &str,
) {
    let face = &registry.faces[id as usize].info;
    let source = FaceSource {
        blob: face.blob.clone(),
        index: face.index,
        postscript_name: face.postscript_name.clone(),
    };
    let face = ManifestFace {
        family: family.to_string(),
        source,
    };
    if !faces.contains(&face) {
        faces.push(face);
    }
}

impl Default for FontconfigRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FontResolver for FontconfigRegistry {
    fn face(&self, id: FaceId) -> &FaceInfo {
        &self.faces[id as usize].info
    }

    fn family(&mut self, family: &str, desc: &FontDesc) -> Option<FaceId> {
        self.sync_system();
        if let Some(f) = self.project_face(family, desc) {
            return Some(f);
        }
        self.get_font_data(family, desc, true)
    }

    fn standard(&mut self, desc: &FontDesc) -> Option<FaceId> {
        self.sync_system();
        self.get_font_data("serif", desc, true)
    }

    fn fallback_for_char(
        &mut self,
        desc: &FontDesc,
        ch: u32,
        primary: FaceId,
        emoji_presentation: bool,
    ) -> Option<FaceId> {
        self.sync_system();
        self.alternate_for_char(desc, ch, primary, emoji_presentation)
            .or_else(|| self.alternate_for_char(desc, ch, primary, !emoji_presentation))
    }

    fn last_resort(&mut self, desc: &FontDesc) -> Option<FaceId> {
        self.sync_system();
        self.get_font_data("sans-serif", desc, true)
            .or_else(|| self.get_font_data("serif", desc, true))
            .or_else(|| {
                let id = self.db.faces().next()?.id;
                self.intern_db_face(id, desc)
            })
    }

    fn variable_face(&mut self, family: &str) -> Option<FaceId> {
        self.sync_system();
        if let Some(v) = self.variable.get(family) {
            return *v;
        }
        let registered = self
            .sources
            .get(family)
            .map(|(data, blob)| (data.clone(), blob.clone()));
        let source = match registered {
            Some(source) => Some(source),
            None => self.installed_variable_source(family),
        };
        let face = source.map(|(data, blob)| {
            self.blobs.insert(blob.clone(), data.clone());
            let ps = name_string(data.as_slice(), 0, 6).unwrap_or_default();
            self.intern_parts(
                data,
                0,
                blob,
                ps,
                family.to_string(),
                Vec::new(),
                false,
                false,
                true,
                None,
            )
        });
        self.variable.insert(family.to_string(), face);
        face
    }
}

fn alternate_family(family: &str) -> Option<&'static str> {
    let f = family.to_ascii_lowercase();
    match f.as_str() {
        "courier" => Some("Courier New"),
        "courier new" => Some("Courier"),
        "times" => Some("Times New Roman"),
        "times new roman" => Some("Times"),
        "arial" => Some("Helvetica"),
        "helvetica" => Some("Arial"),
        _ => None,
    }
}

fn face_matches_family(face: &fontdb::FaceInfo, family: &str) -> bool {
    face.families
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(family))
}

fn face_is_emoji(face: &fontdb::FaceInfo) -> bool {
    face.post_script_name.to_ascii_lowercase().contains("emoji")
        || face
            .families
            .iter()
            .any(|(name, _)| name.to_ascii_lowercase().contains("emoji"))
}

fn style_name(face: &fontdb::FaceInfo) -> String {
    match face.style {
        Style::Normal if face.weight.0 == NORMAL_WEIGHT => "Regular".into(),
        Style::Normal if face.weight.0 >= 700 => "Bold".into(),
        Style::Italic if face.weight.0 >= 700 => "Bold Italic".into(),
        Style::Italic => "Italic".into(),
        Style::Oblique => "Oblique".into(),
        _ => "Regular".into(),
    }
}

fn platform_variation_coords(data: &[u8], index: u32, desc: &FontDesc) -> Vec<(u32, f32)> {
    let mut out = Vec::new();
    for axis in crate::font::axes(data, index) {
        if axis.tag == crate::font::WGHT {
            out.push((axis.tag, desc.weight.clamp(axis.min, axis.max)));
        } else if axis.tag == crate::font::SLNT && desc.italic {
            out.push((axis.tag, axis.min.min(0.0)));
        }
    }
    out.sort_by_key(|c| c.0);
    out
}

fn cmap_covers(data: &[u8], index: u32, ch: u32) -> bool {
    read_fonts::FontRef::from_index(data, index)
        .ok()
        .and_then(|font| font.cmap().ok())
        .and_then(|cmap| cmap.map_codepoint(ch))
        .is_some_and(|glyph| glyph.to_u32() != 0)
}

fn face_covers(info: &FaceInfo, ch: u32) -> bool {
    cmap_covers(info.data.as_slice(), info.index, ch)
}

fn name_string(data: &[u8], index: u32, id: u16) -> Option<String> {
    let font = read_fonts::FontRef::from_index(data, index).ok()?;
    let name = font.name().ok()?;
    for rec in name.name_record() {
        if rec.name_id().to_u16() != id {
            continue;
        }
        if let Ok(s) = rec.string(name.string_data()) {
            let s = s.to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn sanitized_web_font(data: &[u8], index: u32) -> Result<(FontBytes, String), RegistryError> {
    let clean = crate::sanitize::sanitize(data, index).ok_or(RegistryError::NotAFont)?;
    let blob = content_key(&clean);
    Ok((FontBytes::new(clean), blob))
}

#[derive(Clone, PartialEq, Eq)]
struct FontFileStamp {
    path: PathBuf,
    version: crate::file_version::FileVersion,
}
impl FontFileStamp {
    fn new(path: &Path, meta: &std::fs::Metadata) -> Self {
        Self {
            path: path.into(),
            version: crate::file_version::FileVersion::read(meta),
        }
    }
}
#[derive(Default)]
struct FontFiles {
    entries: std::collections::VecDeque<(FontFileStamp, FontBytes)>,
    bytes: usize,
}
fn font_file_snapshot(path: &Path, meta: &std::fs::Metadata) -> Option<FontBytes> {
    const LIMIT: usize = 16 * 1024 * 1024;
    static FILES: std::sync::OnceLock<std::sync::Mutex<FontFiles>> = std::sync::OnceLock::new();
    let files = FILES.get_or_init(Default::default);
    let stamp = FontFileStamp::new(path, meta);
    {
        let mut files = files.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = files.entries.iter().position(|(s, _)| *s == stamp) {
            let entry = files.entries.remove(index).expect("located snapshot");
            let data = entry.1.clone();
            files.entries.push_back(entry);
            return Some(data);
        }
    }
    let data = FontBytes::new(std::fs::read(path).ok()?);
    if data.as_slice().len() > LIMIT
        || FontFileStamp::new(path, &std::fs::metadata(path).ok()?) != stamp
    {
        return Some(data);
    }
    let mut files = files.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, existing)) = files.entries.iter().find(|(s, _)| *s == stamp) {
        return Some(existing.clone());
    }
    let mut i = 0;
    while i < files.entries.len() {
        if files.entries[i].0.path == stamp.path {
            let (_, old) = files.entries.remove(i).expect("old snapshot");
            files.bytes -= old.as_slice().len();
        } else {
            i += 1;
        }
    }
    while files.entries.len() >= 64 || files.bytes + data.as_slice().len() > LIMIT {
        let (_, old) = files.entries.pop_front().expect("cache has retained bytes");
        files.bytes -= old.as_slice().len();
    }
    files.bytes += data.as_slice().len();
    files.entries.push_back((stamp, data.clone()));
    Some(data)
}

fn mappable_font_file(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.starts_with("/usr/share/fonts")
        || path.starts_with("/usr/local/share/fonts")
        || (meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0)
}

struct MappedFont(memmap2::Mmap);

impl AsRef<[u8]> for MappedFont {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

fn installed_family_files(family: &str) -> Vec<PathBuf> {
    let normalize = |s: &str| {
        s.trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_lowercase()
    };
    let key = normalize(family);
    if key.is_empty() {
        return vec![];
    }
    let db = load_database();
    let mut candidates: Vec<(String, bool, PathBuf)> = Vec::new();
    for face in db.faces() {
        let names_match = face.families.iter().any(|(name, _)| normalize(name) == key)
            || normalize(&face.post_script_name) == key;
        if !names_match {
            continue;
        }
        let path = match &face.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => path.clone(),
            fontdb::Source::Binary(_) => continue,
        };
        let regular = face.weight.0 == NORMAL_WEIGHT && face.style == Style::Normal;
        candidates.push((face.post_script_name.clone(), regular, path));
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.sort_by_key(|c| !c.1);
    candidates.into_iter().map(|(_, _, path)| path).collect()
}

pub fn installed_family_axes(family: &str) -> Option<Vec<crate::font::Axis>> {
    let files = installed_family_files(family);
    if files.is_empty() {
        return None;
    }
    for path in files {
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let Ok(file) = read_fonts::FileRef::new(data.as_slice()) else {
            continue;
        };
        for i in 0..file.fonts().count() {
            let axes = crate::font::axes(data.as_slice(), i as u32);
            if !axes.is_empty() {
                return Some(axes);
            }
        }
    }
    Some(vec![])
}
