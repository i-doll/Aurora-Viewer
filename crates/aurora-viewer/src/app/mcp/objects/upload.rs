//! Separate queues keep a pending MCP confirmation from selecting or paying for
//! anything open in the user's import windows.
use super::*;
use crate::{
    imports::{
        self, Choice, Entry, Imports, Source, Status,
        files::{self, Scope},
        mesh::LodSource,
    },
    world::inventory::actions,
};
use aurora_net::inventory::{
    InvItem,
    mesh_upload::Quote,
    upload::{Error as UploadError, Prices},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

type Prepared = Result<Vec<Entry>, String>;
#[derive(Default)]
pub(super) struct Uploads(Option<Box<Batch>>);
struct Batch {
    id: Uuid,
    last_poll: u64,
    loading: Option<mpsc::Receiver<Prepared>>,
    imports: Imports,
    started: bool,
    manifest: Vec<Value>,
    results: Vec<Value>,
    inventory: Vec<InvItem>,
    errors: HashMap<Uuid, UploadError>,
}
impl super::super::Session {
    /// An importer discards unclaimed offers. Deliver each reply exactly once
    /// or the other queue can revoke the offer before confirmation.
    pub(in crate::app) fn route_mesh_quote(&mut self, manual: &mut Imports, request: Uuid, result: Result<Quote, UploadError>) {
        if let Some(batch) = self.objects.uploads.0.as_mut()
            && let [entry] = batch.imports.entries.as_slice()
            && let Some(Source::Mesh(draft)) = &entry.source
            && draft.pending == Some(request)
        {
            if let Err(reason) = &result {
                batch.errors.insert(entry.id, reason.clone());
            }
            batch.imports.mesh_quoted(request, result);
        } else {
            // The manual importer also retires stale or cancelled offers.
            manual.mesh_quoted(request, result);
        }
    }
}

// Rejection fields are sanitized and bounded by aurora-net. Never serialize
// the raw response, uploader capability, or local importer diagnostics.
fn failure_details(error: &UploadError) -> Value {
    use UploadError::*;
    let (kind, outcome) = match error {
        Unknown | Uncertain(_) => ("unconfirmed", "unknown"),
        Verification => ("inventory_unverified", "uploaded_unverified"),
        PriceChanged(_) => ("quote_changed_or_expired", "not_uploaded"),
        MeshPermission => ("mesh_permission", "not_uploaded"),
        Invalid => ("invalid_request", "not_uploaded"),
        Unavailable => ("unavailable", "not_uploaded"),
        Response => ("invalid_response", "not_uploaded"),
        Rejected | Refused(_) => ("rejected", "not_uploaded"),
    };
    let mut detail = json!({"reason":kind,"outcome":outcome});
    let mut message = match error {
        Uncertain(_) => "Upload outcome unknown. Check inventory and balance before retrying.".to_owned(),
        Refused(_) => "Upload refused.".to_owned(),
        PriceChanged(None) => "Quote unavailable or expired. Request a new fee quote.".to_owned(),
        _ => error.to_string(),
    };
    if let Refused(reason) | Uncertain(reason) = error {
        detail["status"] = json!(reason.status);
        detail["identifier"] = json!(reason.identifier);
        for line in &reason.messages {
            message.push(' ');
            message.push_str(line);
        }
    }
    detail["error"] = json!(message);
    detail
}

impl Uploads {
    pub(super) fn observe(&mut self, event: &NetEvent) {
        let Some(b) = self.0.as_mut() else { return };
        if let NetEvent::AssetUploaded { request, result } = event {
            let entry = b.imports.uploading_entry(*request);
            if let (Some(id), Err(reason)) = (entry, result) {
                b.errors.insert(id, reason.clone());
            }
            if let Some(item) = b.imports.uploaded(*request, result.clone()) {
                if let Some(e) = b
                    .imports
                    .entries
                    .iter()
                    .find(|e| Some(e.id) == entry && matches!(e.status, Status::Done(_)))
                {
                    b.results.push(
                        json!({"path":e.path,"name":item.name,"ok":true,"item_id":item.id,"cost":result.as_ref().ok().map(|r|r.cost)}),
                    );
                }
                b.inventory.push(item);
            }
        }
    }
}
fn accepts(p: &Path, c: Choice) -> bool {
    let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(
        (c, ext.as_str()),
        (Choice::Texture, "jpg" | "jpeg" | "png" | "bmp" | "tga")
            | (Choice::Animation, "anim" | "bvh")
            | (Choice::Material, "glb" | "gltf")
            | (Choice::Mesh, "dae" | "glb" | "gltf")
            | (Choice::Sound, "wav")
    )
}
fn local_path(p: &Path) -> Result<(), &'static str> {
    use std::path::{Component, Prefix};
    const NOT_LOCAL: &str = "must be an absolute local path";
    if !p.is_absolute() || p.as_os_str().to_string_lossy().starts_with("//") {
        return Err(NOT_LOCAL);
    }
    let mut current = PathBuf::new();
    for part in p.components() {
        match part {
            Component::Normal(n) if !n.to_string_lossy().contains(':') => {
                current.push(n);
                if current.symlink_metadata().map_err(|e| files::unreadable(&e))?.is_symlink() {
                    return Err(files::LINKED);
                }
            }
            Component::Prefix(prefix) if matches!(prefix.kind(), Prefix::Disk(_)) => current.push(part),
            Component::RootDir => current.push(part),
            _ => return Err(NOT_LOCAL),
        }
    }
    Ok(())
}
/// The name errors give a file: its folder is not repeated to the client.
fn label(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}
fn check_file(p: &Path, c: Choice, root: Option<&Path>) -> Result<(), String> {
    let check = || {
        local_path(p)?;
        if !accepts(p, c) {
            return Err("is not a file type this tool uploads");
        }
        let meta = p.symlink_metadata().map_err(|e| files::unreadable(&e))?;
        if !meta.is_file() {
            return Err(files::NOT_A_FILE);
        }
        if meta.len() > files::SCOPED_LIMIT {
            return Err(files::TOO_LARGE);
        }
        if let Some(root) = root
            && !p.canonicalize().map_err(|e| files::unreadable(&e))?.starts_with(root)
        {
            return Err(r#"is outside "root""#);
        }
        Ok(())
    };
    check().map_err(|reason| format!("{}: {reason}", label(p)))
}
fn root(a: &Value) -> Result<Option<PathBuf>, String> {
    let Some(root) = a["root"].as_str().map(Path::new) else {
        return Ok(None);
    };
    let check = || {
        local_path(root)?;
        let root = root.canonicalize().map_err(|e| files::unreadable(&e))?;
        if root.is_dir() { Ok(root) } else { Err("is not a directory") }
    };
    check().map(Some).map_err(|reason| format!("root: {reason}"))
}
fn chosen(a: &Value, c: Choice, root: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    if ["path", "paths", "dir"].iter().filter(|k| a.get(**k).is_some()).count() != 1 {
        return Err("supply exactly one path, paths or dir".into());
    }
    let mut paths = Vec::new();
    if let Some(path) = a["path"].as_str() {
        paths.push(PathBuf::from(path));
    } else if let Some(entries) = a["paths"].as_array() {
        for e in entries {
            paths.push(PathBuf::from(e.as_str().ok_or("invalid path")?));
        }
    } else if let Some(dir) = a["dir"].as_str() {
        let dir = Path::new(dir);
        if local_path(dir).is_err() || !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err("expected an absolute directory".into());
        }
        for f in dir.read_dir().map_err(|_| "cannot read upload directory")? {
            let path = f.map_err(|_| "cannot list upload files")?.path();
            if accepts(&path, c) {
                paths.push(path);
            }
            if paths.len() > 100 {
                return Err("too many files".into());
            }
        }
        paths.sort();
    }
    if !(1..=100).contains(&paths.len()) {
        return Err("expected 1 to 100 files of the requested type".into());
    }
    for path in &paths {
        check_file(path, c, root)?;
    }
    if paths.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum::<u64>() > 512 * 1024 * 1024 {
        return Err("upload batch too large".into());
    }
    Ok(paths)
}
fn load(a: &Value, c: Choice, prefs: &imports::Preferences) -> Prepared {
    let root = root(a)?;
    let root = root.as_deref();
    let paths = chosen(a, c, root)?;
    let read = |path: &Path, c, textures| {
        files::load_scoped(path, c, prefs, Scope { root, textures }).map_err(|error| format!("{}: {error}", label(path)))
    };
    // Only the shape of a LOD or physics file is used, never its textures.
    let extra = |filename: &str| {
        let path = PathBuf::from(filename);
        check_file(&path, Choice::Mesh, root)?;
        match read(&path, Choice::Mesh, false)?.pop().and_then(|e| e.source) {
            Some(Source::Mesh(m)) => Ok((path, m.scene)),
            _ => Err(format!("{}: could not load mesh file", label(&path))),
        }
    };
    let mut entries = Vec::new();
    for path in paths {
        entries.extend(read(&path, c, a["textures"] == true)?);
        if entries.len() > 100 {
            return Err("too many assets".into());
        }
    }
    if entries.is_empty() || entries.len() > 100 || c == Choice::Mesh && entries.len() != 1 {
        return Err("unexpected number of upload assets".into());
    }
    for (i, e) in entries.iter_mut().enumerate() {
        if !c.accepts(e) || !matches!(e.status, Status::Ready) {
            return Err(format!("{}: invalid or unsupported upload file", label(&e.path)));
        }
        if let Some(name) = a["name"].as_str().or_else(|| a["names"][i].as_str()) {
            e.name = actions::clean_name(name).map_err(|_| "invalid inventory name")?;
        }
        e.selected = true;
        match e.source.as_mut().ok_or("cannot load asset")? {
            Source::Animation {
                bvh: Some(_), animation, ..
            } => {
                let anim = Arc::make_mut(animation);
                let priority = a["priority"].as_i64().unwrap_or(2);
                let hand = a["hand_pose"].as_i64().unwrap_or(1);
                if !(0..=4).contains(&priority) || !(0..=13).contains(&hand) {
                    return Err("invalid animation priority or hand pose".into());
                }
                anim.base_priority = priority as i32;
                for joint in &mut anim.joints {
                    joint.priority = priority as i32;
                }
                anim.hand_pose = hand as u32;
                anim.looping = a["loop"].as_bool().unwrap_or(false);
                anim.ease_in = a["ease_in"].as_f64().map_or(anim.ease_in, |n| n as f32);
                anim.ease_out = a["ease_out"].as_f64().map_or(anim.ease_out, |n| n as f32);
                if ![anim.ease_in, anim.ease_out].iter().all(|x| x.is_finite() && *x >= 0.) {
                    return Err("invalid ease duration".into());
                }
            }
            Source::Mesh(d) => {
                let options = &mut d.options;
                options.scale = a["scale"].as_f64().map_or(options.scale, |n| n as f32);
                if !options.scale.is_finite() || options.scale <= 0. {
                    return Err("invalid mesh scale".into());
                }
                options.textures = a["textures"].as_bool().unwrap_or(options.textures);
                let skinned = d.scene.models.iter().any(|m| m.skin.is_some());
                let joints = d
                    .scene
                    .models
                    .iter()
                    .any(|m| m.skin.as_ref().is_some_and(|s| !s.alternate_bind.is_empty()));
                let rig = &a["rigged"];
                options.skin = rig["skin_weights"].as_bool().unwrap_or(skinned);
                options.joints = rig["joint_positions"].as_bool().unwrap_or(options.skin && joints);
                options.lock_scale = rig["lock_scale_if_joint_position"].as_bool().unwrap_or(false);
                if options.skin && !skinned || options.joints && (!joints || !options.skin) || options.lock_scale && !options.joints {
                    return Err("unsupported rigging options".into());
                }
                options.physics_source = match a["physics"].as_str().unwrap_or("none") {
                    "none" => -1,
                    "lowest" => 0,
                    "low" => 1,
                    "medium" => 2,
                    "high" => 3,
                    "cube" => 4,
                    f => {
                        let (path, scene) = extra(f)?;
                        d.physics_path = Some(path);
                        d.physics_file = Some(scene);
                        5
                    }
                };
                options.decompose = a["analyze"] == true;
                if options.decompose && options.physics_source == -1 {
                    return Err("analyze requires a physics shape".into());
                }
                for (level, k) in ["lowest", "low", "medium"].iter().enumerate() {
                    if let Some(f) = a["lods"][*k].as_str().filter(|x| *x != "auto") {
                        let (path, scene) = extra(f)?;
                        d.lods[level].path = Some(path);
                        d.lods[level].file = Some(scene);
                        d.lods[level].source = LodSource::File;
                    }
                }
                let (_, max) = d.dimensions_and_limit();
                if d.options.scale > max {
                    return Err("mesh scale exceeds region limits".into());
                }
            }
            Source::Sound(sound) if sound.source_bits != Some(16) || sound.source_channels != 1 || sound.duration() > 10. => {
                return Err("expected mono 16-bit PCM WAV up to 10 seconds".into());
            }
            _ => {}
        }
    }
    Ok(entries)
}
pub(super) fn run(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Result<Option<Value>, Error> {
    let confirm = a["confirm"] == true;
    if !app.settings.mcp.upload_enabled {
        return Err(denied("uploads disabled in MCP settings"));
    }
    if state.is_null() {
        if app
            .mcp
            .objects
            .uploads
            .0
            .as_ref()
            .is_some_and(|b| millis().saturating_sub(b.last_poll) < 30000)
        {
            return Err(busy("another upload is pending"));
        }
        let choice = match name {
            "upload.image" => Choice::Texture,
            "upload.animation" => Choice::Animation,
            "upload.sound" => Choice::Sound,
            "upload.material" => Choice::Material,
            "upload.mesh" => Choice::Mesh,
            _ => return Err(invalid("unknown upload type")),
        };
        let mut imports = Imports::default();
        imports.load_preferences = app.settings.imports.clone();
        imports.open(choice);
        let id = Uuid::new_v4();
        let (tx, rx) = mpsc::channel();
        let args = a.clone();
        let prefs = app.settings.imports.clone();
        let ctx = app.egui_ctx.clone();
        app.scene.jobs.execute(move || {
            let _ = tx.send(load(&args, choice, &prefs));
            ctx.request_repaint();
        });
        *state = json!(id);
        app.mcp.objects.uploads.0 = Some(Box::new(Batch {
            id,
            last_poll: millis(),
            loading: Some(rx),
            imports,
            started: false,
            manifest: vec![],
            results: vec![],
            inventory: vec![],
            errors: HashMap::new(),
        }));
        return Ok(None);
    }
    let Some(mut b) = app.mcp.objects.uploads.0.take() else {
        return Err(busy("upload cancelled"));
    };
    if *state != json!(b.id) {
        app.mcp.objects.uploads.0 = Some(b);
        return Err(busy("upload expired"));
    }
    b.last_poll = millis();
    let result = b.poll(app, a, confirm);
    if matches!(result, Ok(None)) {
        app.mcp.objects.uploads.0 = Some(b);
    }
    result
}
// Imports::open groups paid imports under Bulk. The loaded entry tells us
// whether this single-file request needs a simulator quote before pricing.
fn begin_mesh_quote(
    imp: &mut Imports,
    ctx: &egui::Context,
    jobs: &crate::scene::jobs::Jobs,
    world: &World,
    prefs: &crate::ui::inventory::InventoryPreferences,
) {
    if let [entry] = imp.entries.as_slice()
        && Imports::type_choice(entry) == Choice::Mesh
    {
        imp.quote_mesh(entry.id, ctx, jobs, world, prefs, imp.load_preferences.permissions());
    }
}

impl Batch {
    fn finish(&mut self) -> Value {
        for entry in &self.imports.entries {
            if matches!(entry.status, Status::Error(_) | Status::Cancelled) {
                let mut row = if let Some(reason) = self.errors.get(&entry.id) {
                    failure_details(reason)
                } else if matches!(entry.status, Status::Cancelled) {
                    json!({"error":"Upload cancelled","outcome":"not_uploaded"})
                } else {
                    json!({"error":"Local upload preparation failed","outcome":"not_uploaded"})
                };
                row["ok"] = json!(false);
                row["name"] = json!(entry.name);
                row["path"] = json!(entry.path);
                self.results.push(row);
            }
        }
        let uploaded = self.results.iter().filter(|v| v["ok"] == true).count();
        let uncertain = self
            .results
            .iter()
            .filter(|v| matches!(v["outcome"].as_str(), Some("unknown" | "uploaded_unverified")))
            .count();
        json!({"uploaded":uploaded,"failed":self.manifest.len().saturating_sub(uploaded),"results":self.results,
            "uncertain":uncertain,"confirmed_cost":self.imports.spent,"total_cost":(uncertain==0).then_some(self.imports.spent)})
    }

    fn poll(&mut self, app: &mut App, a: &Value, confirm: bool) -> Result<Option<Value>, Error> {
        if !self.inventory.is_empty() {
            app.world.inventory.add_items(std::mem::take(&mut self.inventory));
        }
        let w = &app.world;
        let imp = &mut self.imports;
        if let Some(rx) = &self.loading {
            imp.entries = match rx.try_recv() {
                Ok(v) => v.map_err(invalid)?,
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(_) => return Err(busy("import worker stopped")),
            };
            self.loading = None;
            for entry in &mut imp.entries {
                let source = entry.source.as_ref().ok_or_else(|| invalid("missing upload asset"))?;
                entry.folder = if a.get("dest").is_some() {
                    super::super::assets::folder(&w.inventory, string(a, "dest")?)?
                } else {
                    Imports::default_folder(w, &app.settings.inventory, source.kind())
                };
                self.manifest
                    .push(json!({"path":entry.path,"name":entry.name,"folder_id":entry.folder}));
            }
            begin_mesh_quote(imp, &app.egui_ctx, &app.scene.jobs, w, &app.settings.inventory);
        }
        for entry in &imp.entries {
            if !actions::destination(&w.inventory, entry.folder) || !w.rlva_wear_locks().folder_allows(entry.folder, true) {
                return Err(denied("invalid or locked destination"));
            }
        }
        if self.started && !imp.busy() {
            return Ok(Some(self.finish()));
        }
        if !self.started {
            let mut mesh = json!({});
            let mut token = None;
            if let Some(Source::Mesh(d)) = imp.entries.first().and_then(|e| e.source.as_ref()) {
                if d.pending.is_some() {
                    for cmd in imp.poll(&app.egui_ctx, &app.scene.jobs, w, &app.settings.inventory) {
                        if !matches!(cmd, NetCommand::QuoteMesh { .. } | NetCommand::DiscardMeshQuote(_)) {
                            return Err(denied("unexpected command before confirmation"));
                        }
                        send(app, cmd)?;
                    }
                    return Ok(None);
                }
                let q = d.quote.as_ref().ok_or_else(|| {
                    let Some(reason) = self.errors.get(&imp.entries[0].id) else {
                        return denied("mesh preparation failed before a fee was returned");
                    };
                    let mut failure = denied("mesh fee request failed");
                    failure.data = failure_details(reason);
                    failure
                })?;
                token = Some(q.token);
                mesh["land_impact"] = json!(q.data["resource_cost"].as_f64());
                mesh["weights"] = json!({"streaming":q.data["model_streaming_cost"].as_f64(),"physics":q.data["physics_cost"].as_f64(),"simulation":q.data["simulation_cost"].as_f64()});
                if let Some(prep) = &d.prepared {
                    for (i, k) in ["lowest", "low", "medium", "high"].iter().enumerate() {
                        let n: usize = prep
                            .lods
                            .iter()
                            .filter_map(|lod| lod[i].as_ref())
                            .flat_map(|m| &m.faces)
                            .map(|f| f.indices.len() / 3)
                            .sum();
                        mesh["triangles"][*k] = json!(n);
                    }
                }
            }
            let prices = if app.demo {
                imp.demo_prices()
            } else {
                w.login.as_ref().map(|l| Prices::from_login(&l.raw)).unwrap_or_default()
            }
            .with_fallback(w.upload_cost);
            let total = imp.total(&prices).ok_or_else(|| busy("upload price unavailable"))?;
            if !confirm {
                if let Some(token) = token {
                    send(app, NetCommand::DiscardMeshQuote(token))?;
                }
                mesh["dry_run"] = json!(true);
                mesh["total_cost"] = json!(total);
                mesh["files"] = json!(self.manifest);
                return Ok(Some(mesh));
            }
            imp.start(w, &app.settings.inventory, &app.settings.imports, &prices);
            if !imp.busy() {
                return Err(denied("upload rejected, check balance, destination and permissions"));
            }
            self.started = true;
        }
        for cmd in imp.poll(&app.egui_ctx, &app.scene.jobs, w, &app.settings.inventory) {
            send(app, cmd)?;
        }
        Ok(None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mesh_in_bulk_requests_a_fee_before_upload() {
        use crate::scene::avatar::AvatarLibrary;
        let skeleton = aurora_assets::Skeleton::parse(AvatarLibrary::skeleton_xml()).unwrap();
        let scene = aurora_assets::import_mesh::collada::parse(imports::demo::DAE.as_bytes(), &skeleton).unwrap();
        let draft = imports::mesh::Draft::new(scene, HashMap::new());
        for succeed in [true, false] {
            let entry = Entry::new("cube.dae".into(), Ok(Source::Mesh(Box::new(draft.clone()))), Default::default());
            confirm_offline(entry, succeed);
        }
    }

    fn confirm_offline(mut entry: Entry, succeed: bool) {
        use crate::scene::{avatar::AvatarLibrary, jobs::Jobs};
        let ctx = egui::Context::default();
        let mut world = World::new(Arc::new(AvatarLibrary::load()));
        let (jobs, _results) = Jobs::new();
        let prefs = Default::default();
        let mut imp = Imports::default();
        imp.open(Choice::Mesh);
        assert_eq!(imp.choice, Choice::Bulk);
        world.inventory.root = Uuid::new_v4();
        entry.folder = Uuid::new_v4();
        world.inventory.created_folders(vec![aurora_net::inventory::InvFolder {
            id: entry.folder,
            parent: world.inventory.root,
            type_default: -1,
            ..Default::default()
        }]);
        entry.selected = true;
        imp.entries.push(entry);
        begin_mesh_quote(&mut imp, &ctx, &jobs, &world, &prefs);
        let Some(Source::Mesh(mesh)) = &imp.entries[0].source else {
            panic!("missing mesh")
        };
        let request = mesh.pending.expect("Bulk mesh must start fee preparation");
        assert_eq!(imp.total(&Prices::default()), None);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let commands = imp.poll(&ctx, &jobs, &world, &prefs);
            if !commands.is_empty() {
                assert!(matches!(commands.as_slice(), [NetCommand::QuoteMesh { request: id, .. }] if *id == request));
                break;
            }
            assert!(Instant::now() < deadline, "missing fee request: {}", imp.message);
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut session = crate::app::mcp::Session::default();
        let mut manual = Imports::default();
        let manual_request = Uuid::new_v4();
        let Some(Source::Mesh(draft)) = &imp.entries[0].source else {
            panic!("missing mesh")
        };
        let mut other = Entry::new("other.dae".into(), Ok(Source::Mesh(draft.clone())), Default::default());
        let Some(Source::Mesh(other_draft)) = &mut other.source else {
            unreachable!()
        };
        other_draft.pending = Some(manual_request);
        manual.entries.push(other);
        session.objects.uploads.0 = Some(Box::new(Batch {
            id: Uuid::new_v4(),
            last_poll: millis(),
            loading: None,
            imports: imp,
            started: false,
            manifest: vec![json!({})],
            results: vec![],
            inventory: vec![],
            errors: HashMap::new(),
        }));
        let token = Uuid::new_v4();
        let quote = Quote {
            token,
            cost: 0,
            data: aurora_llsd::Llsd::Undef,
        };
        let other_quote = Quote {
            token: Uuid::new_v4(),
            cost: 17,
            data: aurora_llsd::Llsd::Undef,
        };
        session.objects.observe(&NetEvent::MeshQuoted {
            request: manual_request,
            result: Ok(other_quote.clone()),
        });
        session.route_mesh_quote(&mut manual, manual_request, Ok(other_quote));
        let Some(Source::Mesh(other)) = &manual.entries[0].source else {
            unreachable!()
        };
        assert_eq!(other.quote.as_ref().unwrap().cost, 17);
        session.objects.observe(&NetEvent::MeshQuoted {
            request,
            result: Ok(quote.clone()),
        });
        session.route_mesh_quote(&mut manual, request, Ok(quote));
        assert!(manual.discarded_quotes.is_empty());
        let imp = &mut session.objects.uploads.0.as_mut().unwrap().imports;
        assert!(imp.discarded_quotes.is_empty());
        assert_eq!(imp.total(&Prices::default()), Some(0));
        assert!(imp.poll(&ctx, &jobs, &world, &prefs).is_empty());
        imp.start(&world, &prefs, &Default::default(), &Prices::default());
        let commands = imp.poll(&ctx, &jobs, &world, &prefs);
        let [NetCommand::UploadMesh { request, token: used }] = commands.as_slice() else {
            panic!("expected a single confirmation: {}", imp.message)
        };
        assert_eq!(*used, token);
        assert!(imp.poll(&ctx, &jobs, &world, &prefs).is_empty());
        let item_id = Uuid::new_v4();
        let result = if succeed {
            Ok(aurora_net::inventory::upload::Receipt {
                cost: 0,
                item: InvItem {
                    id: item_id,
                    ..Default::default()
                },
            })
        } else {
            Err(UploadError::Uncertain(aurora_net::inventory::upload::Rejection::from_message(
                "Invalid physics https://example.invalid/private /home/private",
            )))
        };
        session.objects.observe(&NetEvent::AssetUploaded { request: *request, result });
        let batch = session.objects.uploads.0.as_mut().unwrap();
        assert!(!batch.imports.busy());
        let report = batch.finish();
        if succeed {
            assert_eq!(report["uploaded"], 1);
            assert_eq!(batch.inventory[0].id, item_id);
            assert_eq!(report["total_cost"], 0);
        } else {
            assert_eq!(report["uncertain"], 1);
            assert!(report["total_cost"].is_null());
            assert!(report["results"][0]["error"].as_str().unwrap().contains("Invalid physics"));
            assert!(!report.to_string().contains("private"));
        }
    }

    #[test]
    fn expired_mesh_offer_is_distinct_from_an_unknown_upload() {
        assert_eq!(
            failure_details(&UploadError::PriceChanged(None))["reason"],
            "quote_changed_or_expired"
        );
        assert_eq!(failure_details(&UploadError::Unknown)["outcome"], "unknown");
        assert_eq!(failure_details(&UploadError::Verification)["outcome"], "uploaded_unverified");
    }

    #[test]
    fn upload_files_are_type_checked_before_loading() {
        assert!(accepts(Path::new("hat.GLB"), Choice::Mesh));
        assert!(!accepts(Path::new("hat.GLB"), Choice::Animation));
        assert!(!accepts(Path::new("image.png.txt"), Choice::Texture));
        assert!(chosen(&json!({"dir":"here","path":"image.png"}), Choice::Texture, None).is_err());
        assert!(chosen(&json!({"path":"relative.png"}), Choice::Texture, None).is_err());
    }
}

#[cfg(test)]
mod root_tests {
    use super::*;

    /// `materials/` and `textures/` side by side in a project, with a texture
    /// outside that project.
    struct Project(PathBuf);
    impl Project {
        fn new() -> Self {
            // Neither the temporary folder of macOS (a link) nor the canonical
            // form of Windows (`\\?\`) is a path the tools accept.
            let temp = std::env::temp_dir();
            let temp = if cfg!(windows) { temp } else { temp.canonicalize().unwrap() };
            let base = temp.join(format!("aurora-mcp-root-{}", Uuid::new_v4()));
            for dir in ["project/materials", "project/textures"] {
                std::fs::create_dir_all(base.join(dir)).unwrap();
            }
            for file in ["project/textures/map.png", "project/materials/beside.png", "secret.png"] {
                image::save_buffer(base.join(file), &[90; 4 * 4 * 4], 4, 4, image::ColorType::Rgba8).unwrap();
            }
            Self(base)
        }
        fn root(&self) -> PathBuf {
            self.0.join("project")
        }
        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.root().join("materials").join(name);
            std::fs::write(&path, text).unwrap();
            path
        }
        fn material(&self, uri: &str) -> PathBuf {
            let json = json!({"asset":{"version":"2.0"},"images":[{"uri":uri}],"textures":[{"source":0}],
                "materials":[{"normalTexture":{"index":0}}]});
            self.write("suit.gltf", &json.to_string())
        }
        /// A triangle whose buffer is `buffer` and whose texture is `uri`.
        fn mesh(&self, buffer: &str, uri: &str) -> PathBuf {
            let points: [f32; 9] = [0., 0., 0., 1., 0., 0., 0., 1., 1.];
            let bytes: Vec<_> = points.into_iter().flat_map(f32::to_le_bytes).collect();
            for dir in ["materials", "textures"] {
                std::fs::write(self.root().join(dir).join("mesh.bin"), &bytes).unwrap();
            }
            let json = json!({"asset":{"version":"2.0"},"buffers":[{"uri":buffer,"byteLength":bytes.len()}],
                "bufferViews":[{"buffer":0,"byteLength":bytes.len()}],
                "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,1]}],
                "images":[{"uri":uri}],"textures":[{"source":0}],
                "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}],
                "meshes":[{"primitives":[{"attributes":{"POSITION":0},"material":0}]}],
                "nodes":[{"mesh":0}],"scenes":[{"nodes":[0]}],"scene":0});
            self.write("model.gltf", &json.to_string())
        }
        fn collada(&self, uri: &str) -> PathBuf {
            let library = format!(
                r##"<library_images><image id="map"><init_from>{uri}</init_from></image></library_images>
<library_effects><effect id="fx"><profile_COMMON><technique sid="common"><lambert><diffuse><texture texture="map" texcoord="UV"/></diffuse></lambert></technique></profile_COMMON></effect></library_effects>
<library_materials><material id="cloth" name="cloth"><instance_effect url="#fx"/></material></library_materials><library_geometries>"##
            );
            let text = imports::demo::DAE
                .replace("<library_geometries>", &library)
                .replace(r#"<triangles count="12">"#, r#"<triangles count="12" material="cloth">"#)
                .replace(
                    r##"<instance_geometry url="#cube"/>"##,
                    r##"<instance_geometry url="#cube"><bind_material><technique_common><instance_material symbol="cloth" target="#cloth"/></technique_common></bind_material></instance_geometry>"##,
                );
            self.write("model.dae", &text)
        }
    }
    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn load_with(args: Value, choice: Choice) -> Result<Vec<Entry>, String> {
        load(&args, choice, &Default::default()).map_err(|e| e.to_string())
    }
    fn refused(args: Value, choice: Choice) -> String {
        load_with(args, choice).err().expect("must be refused")
    }
    fn mesh_images(entries: &[Entry]) -> usize {
        match &entries[0].source {
            Some(Source::Mesh(draft)) => draft.images.len(),
            _ => panic!("mesh"),
        }
    }
    /// The three kinds of file that name a texture, each with its arguments.
    fn each(project: &Project, uri: &str) -> [(Value, Choice, &'static str); 3] {
        [
            (json!({"path":project.material(uri)}), Choice::Material, "suit.gltf"),
            (
                json!({"path":project.mesh("mesh.bin", uri),"textures":true}),
                Choice::Mesh,
                "model.gltf",
            ),
            (json!({"path":project.collada(uri),"textures":true}), Choice::Mesh, "model.dae"),
        ]
    }

    #[test]
    fn a_sibling_texture_needs_root() {
        let project = Project::new();
        for (mut args, choice, file) in each(&project, "../textures/map.png") {
            assert_eq!(
                refused(args.clone(), choice),
                format!(r#"{file}: "../textures/map.png" is outside the import directory; pass "root" to allow it"#)
            );
            args["root"] = json!(project.root());
            let entries = load_with(args, choice).expect("loads with root");
            match &entries[0].source {
                Some(Source::Material { images, .. }) => assert!(images[1].is_some()),
                _ => assert_eq!(mesh_images(&entries), 1),
            }
        }
    }

    #[test]
    fn a_texture_beside_the_file_loads_without_root() {
        let project = Project::new();
        for (args, choice, file) in each(&project, "beside.png") {
            assert!(load_with(args, choice).is_ok(), "{file}");
        }
    }

    #[test]
    fn root_does_not_open_anything_outside_it() {
        let project = Project::new();
        let absolute = project.0.join("secret.png").to_string_lossy().replace('\\', "/");
        let mut cases = vec![
            ("../../secret.png", "is outside \"root\""),
            ("%2e%2e/%2e%2e/secret.png", "is outside \"root\""),
            // even when the path comes back into the root
            ("../../project/textures/map.png", "is outside \"root\""),
            (absolute.as_str(), "is not a relative local path"),
            ("file:/secret.png", "is not a relative local path"),
            ("%5c%5cserver/map.png", "is not a relative local path"),
        ];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(project.0.join("secret.png"), project.root().join("textures/link.png")).unwrap();
            std::os::unix::fs::symlink(&project.0, project.root().join("linked")).unwrap();
            cases.push(("../textures/link.png", "is or goes through a symbolic link"));
            cases.push(("../linked/secret.png", "is or goes through a symbolic link"));
        }
        for (uri, reason) in cases.drain(..) {
            for (mut args, choice, file) in each(&project, uri) {
                args["root"] = json!(project.root());
                assert_eq!(refused(args, choice), format!("{file}: {uri:?} {reason}"));
            }
        }
        for (mut args, choice, file) in each(&project, "https://example.invalid/map.png") {
            args["root"] = json!(project.root());
            let error = refused(args, choice);
            assert!(
                error.starts_with(&format!(r#"{file}: "https://example.invalid/map.png" is "#)),
                "{error}"
            );
        }
    }

    #[test]
    fn an_encoded_parent_is_refused_without_root() {
        let project = Project::new();
        for (args, choice, file) in each(&project, "%2e%2e/textures/map.png") {
            let error = refused(args, choice);
            assert!(
                error.starts_with(&format!(r#"{file}: "%2e%2e/textures/map.png" is outside"#)),
                "{error}"
            );
        }
    }

    #[test]
    fn missing_disallowed_and_broken_resources_have_their_own_reason() {
        let project = Project::new();
        std::fs::write(project.root().join("textures/notes.txt"), b"private").unwrap();
        std::fs::write(project.root().join("textures/broken.png"), b"not an image").unwrap();
        for (uri, reason) in [
            ("../textures/none.png", "was not found"),
            ("../textures/notes.txt", "is not an allowed texture or buffer file type"),
            ("../textures/broken.png", "could not be loaded: "),
        ] {
            for (mut args, choice, file) in each(&project, uri) {
                args["root"] = json!(project.root());
                let error = refused(args, choice);
                assert!(error.starts_with(&format!("{file}: {uri:?} {reason}")), "{error}");
            }
        }
    }

    #[test]
    fn a_mesh_uploaded_without_its_textures_does_not_need_them() {
        let project = Project::new();
        for path in [
            project.mesh("mesh.bin", "../textures/map.png"),
            project.collada("../textures/map.png"),
        ] {
            assert_eq!(mesh_images(&load_with(json!({"path":path}), Choice::Mesh).expect("geometry")), 0);
        }
    }

    #[test]
    fn lod_and_physics_files_follow_root_and_name_themselves() {
        let project = Project::new();
        let main = project.collada("beside.png");
        let part = project.mesh("../textures/mesh.bin", "../textures/map.png");
        let missing = project.root().join("materials/none.dae");
        let outside = project.0.join("outside.dae");
        std::fs::write(&outside, imports::demo::DAE).unwrap();
        for key in ["lods", "physics"] {
            let args = |file: &Path| match key {
                "lods" => json!({"path":main,"lods":{"low":file}}),
                _ => json!({"path":main,"physics":file}),
            };
            assert_eq!(
                refused(args(&part), Choice::Mesh),
                r#"model.gltf: "../textures/mesh.bin" is outside the import directory; pass "root" to allow it"#
            );
            assert_eq!(refused(args(&missing), Choice::Mesh), "none.dae: was not found");
            let mut with_root = args(&part);
            with_root["root"] = json!(project.root());
            assert!(load_with(with_root, Choice::Mesh).is_ok(), "{key}");
            assert!(load_with(args(&outside), Choice::Mesh).is_ok(), "{key}");
            let mut with_root = args(&outside);
            with_root["root"] = json!(project.root());
            assert_eq!(refused(with_root, Choice::Mesh), r#"outside.dae: is outside "root""#);
        }
    }

    #[test]
    fn root_is_a_real_absolute_directory_holding_the_asset() {
        let project = Project::new();
        let path = project.material("beside.png");
        for (root, error) in [
            (json!("project"), "root: must be an absolute local path"),
            (json!(project.root().join("..")), "root: must be an absolute local path"),
            (json!(project.root().join("none")), "root: was not found"),
            (json!(path), "root: is not a directory"),
            (json!(project.root().join("textures")), r#"suit.gltf: is outside "root""#),
        ] {
            assert_eq!(refused(json!({"path":path,"root":root}), Choice::Material), error);
        }
        #[cfg(unix)]
        {
            let link = project.0.join("link");
            std::os::unix::fs::symlink(project.root(), &link).unwrap();
            assert_eq!(
                refused(json!({"path":path,"root":link}), Choice::Material),
                "root: is or goes through a symbolic link"
            );
        }
    }

    #[test]
    fn upload_files_say_why_they_are_refused() {
        let project = Project::new();
        let path = project.root().join("materials/none.gltf");
        assert_eq!(refused(json!({"path":path}), Choice::Material), "none.gltf: was not found");
        assert_eq!(
            refused(json!({"path":project.root().join("textures/map.png")}), Choice::Material),
            "map.png: is not a file type this tool uploads"
        );
    }

    #[test]
    fn only_material_and_mesh_uploads_take_root() {
        for (name, accepted) in [("upload.material", true), ("upload.mesh", true), ("upload.image", false)] {
            let Ok(schema) = crate::app::mcp::schema(name) else {
                panic!("no schema for {name}")
            };
            let args = json!({"path":"/project/file","root":"/project"});
            assert_eq!(crate::app::mcp::valid(schema, &args), accepted, "{name}");
        }
    }
}
