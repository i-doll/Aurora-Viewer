//! Separate queues keep a pending MCP confirmation from selecting or paying for
//! anything open in the user's import windows.
use super::*;
use crate::{
    imports::{self, Choice, Entry, Imports, Source, Status, mesh::LodSource},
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

type Prepared = Result<Vec<Entry>, &'static str>;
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
fn local_path(p: &Path) -> bool {
    use std::path::{Component, Prefix};
    if !p.is_absolute() || p.as_os_str().to_string_lossy().starts_with("//") {
        return false;
    }
    let mut current = PathBuf::new();
    for part in p.components() {
        match part {
            Component::Normal(n) if !n.to_string_lossy().contains(':') => {
                current.push(n);
                if !current.symlink_metadata().is_ok_and(|m| !m.is_symlink()) {
                    return false;
                }
            }
            Component::Prefix(prefix) if matches!(prefix.kind(), Prefix::Disk(_)) => current.push(part),
            Component::RootDir => current.push(part),
            _ => return false,
        }
    }
    true
}
fn valid_file(p: &Path, c: Choice) -> bool {
    local_path(p) && accepts(p, c) && p.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() <= 256 * 1024 * 1024)
}
fn files(a: &Value, c: Choice) -> Result<Vec<PathBuf>, &'static str> {
    if ["path", "paths", "dir"].iter().filter(|k| a.get(**k).is_some()).count() != 1 {
        return Err("supply exactly one path, paths or dir");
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
        if !local_path(dir) || !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err("expected an absolute directory");
        }
        for f in dir.read_dir().map_err(|_| "cannot read upload directory")? {
            let path = f.map_err(|_| "cannot list upload files")?.path();
            if accepts(&path, c) {
                paths.push(path);
            }
            if paths.len() > 100 {
                return Err("too many files");
            }
        }
        paths.sort();
    }
    if !(1..=100).contains(&paths.len()) || paths.iter().any(|p| !valid_file(p, c)) {
        return Err("expected 1 to 100 regular files of the requested type with absolute paths");
    }
    if paths.iter().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum::<u64>() > 512 * 1024 * 1024 {
        return Err("upload batch too large");
    }
    Ok(paths)
}
fn load(a: &Value, c: Choice, prefs: &imports::Preferences) -> Prepared {
    let paths = files(a, c)?;
    let extra = |filename: &str| {
        let path = PathBuf::from(filename);
        if !valid_file(&path, Choice::Mesh) {
            return Err("invalid mesh file");
        }
        let mut entries = imports::files::load_scoped(&path, Choice::Mesh, prefs).map_err(|_| "invalid mesh file")?;
        match entries.pop().and_then(|e| e.source) {
            Some(Source::Mesh(m)) => Ok((path, m.scene)),
            _ => Err("could not load mesh file"),
        }
    };
    let mut entries = Vec::new();
    for path in paths {
        entries.extend(imports::files::load_scoped(&path, c, prefs).map_err(|_| "invalid upload file")?);
        if entries.len() > 100 {
            return Err("too many assets");
        }
    }
    if entries.is_empty() || entries.len() > 100 || c == Choice::Mesh && entries.len() != 1 {
        return Err("unexpected number of upload assets");
    }
    for (i, e) in entries.iter_mut().enumerate() {
        if !c.accepts(e) || !matches!(e.status, Status::Ready) {
            return Err("invalid or unsupported upload file");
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
                    return Err("invalid animation priority or hand pose");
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
                    return Err("invalid ease duration");
                }
            }
            Source::Mesh(d) => {
                let options = &mut d.options;
                options.scale = a["scale"].as_f64().map_or(options.scale, |n| n as f32);
                if !options.scale.is_finite() || options.scale <= 0. {
                    return Err("invalid mesh scale");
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
                    return Err("unsupported rigging options");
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
                    return Err("analyze requires a physics shape");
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
                    return Err("mesh scale exceeds region limits");
                }
            }
            Source::Sound(sound) if sound.source_bits != Some(16) || sound.source_channels != 1 || sound.duration() > 10. => {
                return Err("expected mono 16-bit PCM WAV up to 10 seconds");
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
        assert!(files(&json!({"dir":"here","path":"image.png"}), Choice::Texture).is_err());
        assert!(files(&json!({"path":"relative.png"}), Choice::Texture).is_err());
    }
}
