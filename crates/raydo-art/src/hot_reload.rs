//! `raydo session reload`: compare a new build with the APK that a Guest App
//! Process runs, and stage what the guest needs to take over the change.
//!
//! The compare decides three things: refuse (another package or signer), start
//! the app again (a change that no running process can take), or swap. For a
//! swap, `HotReload.java` in the guest reads the staged `plan.txt`.

use crate::{Error, Result};
use raydo_apk::Apk;
use raydo_dex::decode::{decode, payload_len};
use raydo_dex::encoded::{EncodedAnnotation, EncodedValue};
use raydo_dex::hash::{adler32, sha1};
use raydo_dex::opcode::Format;
use raydo_dex::{ClassDef, DexFile, DexResult};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

/// The reload directory in the app's `code_cache`.
const STAGE_DIR: &str = "code_cache/raydo-reload";
/// ART keeps a copy of the DEX data of each redefined class. After this many
/// bytes the app starts again, so that many reloads cannot use up the memory.
const MAX_REDEFINED_BYTES: u64 = 256 * 1024 * 1024;

/// How a loaded class can take over its new version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassChange {
    /// Only method bodies, annotations or debug data differ.
    Body,
    /// Methods or fields were added.
    Structural,
    /// ART cannot redefine the class while it is loaded.
    Restart(String),
}

/// One changed class: its Java name, how it changed, and its new DEX file.
#[derive(Debug)]
pub struct ChangedClass {
    pub name: String,
    pub change: ClassChange,
    pub dex: Vec<u8>,
}

/// The difference between the running APK and the new one.
#[derive(Debug, Default)]
pub struct Changes {
    pub classes: Vec<ChangedClass>,
    pub classes_added: usize,
    pub resources_changed: usize,
    /// Why the running process cannot take the new APK at all.
    pub restart: Option<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
            && self.classes_added == 0
            && self.resources_changed == 0
            && self.restart.is_none()
    }
}

/// Compare two builds of one package. `Err` holds an error code and its text
/// when the new APK is not an update of the old one.
pub fn compare(old: &Apk, new: &Apk) -> std::result::Result<Changes, (&'static str, String)> {
    let bad_apk = |e: raydo_apk::ApkError| ("INVALID_APK", e.to_string());
    let old_manifest = old.manifest().map_err(bad_apk)?;
    let new_manifest = new.manifest().map_err(bad_apk)?;
    if old_manifest.package != new_manifest.package {
        return Err((
            "PACKAGE_MISMATCH",
            format!(
                "the session runs {}, the new APK is {}",
                old_manifest.package, new_manifest.package
            ),
        ));
    }
    if new.signing_certificates.is_empty() || old.signing_certificates != new.signing_certificates {
        return Err((
            "SIGNATURE_MISMATCH",
            format!(
                "the new APK of {} has another signer than the installed one",
                new_manifest.package
            ),
        ));
    }
    let mut changes = Changes::default();
    let files = |apk: &Apk| -> BTreeMap<String, (u32, u64)> {
        apk.entries
            .iter()
            .filter(|e| !e.is_dir && !is_signature_file(&e.name))
            .map(|e| (e.name.clone(), (e.crc32, e.size)))
            .collect()
    };
    let (old_files, new_files) = (files(old), files(new));
    let names: BTreeSet<&String> = old_files.keys().chain(new_files.keys()).collect();
    let mut dex = BTreeSet::new();
    for name in names {
        if old_files.get(name) == new_files.get(name) {
            continue;
        }
        if name == "AndroidManifest.xml" {
            changes.restart = Some("AndroidManifest.xml changed".into());
        } else if name.starts_with("lib/") {
            changes
                .restart
                .get_or_insert_with(|| format!("the native library {name} changed"));
        } else if name.ends_with(".dex") && !name.contains('/') {
            dex.insert(name.clone());
        } else {
            changes.resources_changed += 1;
        }
    }
    if !old_manifest.application.debuggable.unwrap_or(false) {
        changes
            .restart
            .get_or_insert_with(|| "the installed app is not debuggable".into());
    }
    let bad_dex = |e: raydo_dex::DexError| ("INVALID_APK", e.to_string());
    compare_classes(old, new, &dex, &mut changes).map_err(bad_dex)?;
    guard_native_ids(new, &mut changes);
    Ok(changes)
}

fn is_signature_file(name: &str) -> bool {
    name.strip_prefix("META-INF/").is_some_and(|file| {
        file == "MANIFEST.MF"
            || [".SF", ".RSA", ".DSA", ".EC"].iter().any(|s| file.ends_with(s))
    })
}

/// Compare the classes of the DEX files that differ. Tools move classes
/// between DEX files, so a class counts as changed only by its own content.
fn compare_classes(
    old: &Apk,
    new: &Apk,
    names: &BTreeSet<String>,
    changes: &mut Changes,
) -> DexResult<()> {
    let parse = |apk: &Apk| -> DexResult<Vec<DexFile>> {
        apk.dex_files
            .iter()
            .filter(|d| names.contains(&d.name))
            .map(|d| DexFile::parse(d.bytes.clone()))
            .collect()
    };
    let (old_dex, new_dex) = (parse(old)?, parse(new)?);
    let mut before: HashMap<&str, (&DexFile, &ClassDef)> = HashMap::new();
    for dex in &old_dex {
        for def in dex.class_defs() {
            before.entry(dex.class_descriptor(def)?).or_insert((dex, def));
        }
    }
    let mut seen = BTreeSet::new();
    for dex in &new_dex {
        for (index, def) in dex.class_defs().iter().enumerate() {
            let descriptor = dex.class_descriptor(def)?;
            if !seen.insert(descriptor.to_string()) {
                continue;
            }
            let Some((old_dex, old_def)) = before.get(descriptor) else {
                changes.classes_added += 1;
                continue;
            };
            let (old_shape, new_shape) = (shape(old_dex, old_def)?, shape(dex, def)?);
            if old_shape == new_shape {
                continue;
            }
            changes.classes.push(ChangedClass {
                name: java_name(descriptor),
                change: class_change(&old_shape, &new_shape),
                dex: single_class_dex(dex, index)?,
            });
        }
    }
    Ok(())
}

fn java_name(descriptor: &str) -> String {
    descriptor
        .trim_start_matches('L')
        .trim_end_matches(';')
        .replace('/', ".")
}

/// The content of a class without the index numbers of its DEX file.
#[derive(PartialEq)]
struct Shape {
    /// Access flags, superclass and interfaces.
    header: String,
    fields: BTreeMap<String, u32>,
    methods: BTreeMap<String, u32>,
    /// What runs only once, when ART initialises the class.
    initializer: Vec<u8>,
    /// Everything else: code, line numbers, annotations, the source file.
    body: Vec<u8>,
}

fn class_change(old: &Shape, new: &Shape) -> ClassChange {
    let restart = |why: String| ClassChange::Restart(why);
    if old.header != new.header {
        return restart("its superclass, interfaces or modifiers changed".into());
    }
    for (kind, old, new) in [
        ("field", &old.fields, &new.fields),
        ("method", &old.methods, &new.methods),
    ] {
        for (name, flags) in old {
            match new.get(name) {
                None => return restart(format!("the {kind} {name} was removed")),
                Some(now) if now != flags => {
                    return restart(format!("the modifiers of the {kind} {name} changed"))
                }
                Some(_) => {}
            }
        }
    }
    if old.initializer != new.initializer {
        return restart("its static initializer changed, and that runs only once".into());
    }
    if old.fields.len() != new.fields.len() || old.methods.len() != new.methods.len() {
        ClassChange::Structural
    } else {
        ClassChange::Body
    }
}

fn shape(dex: &DexFile, def: &ClassDef) -> DexResult<Shape> {
    let mut header = format!("{:x} {:?}", def.access_flags, dex.superclass_descriptor(def)?);
    for interface in &def.interfaces {
        header.push(' ');
        header.push_str(dex.type_descriptor(*interface)?);
    }
    let mut shape = Shape {
        header,
        fields: BTreeMap::new(),
        methods: BTreeMap::new(),
        initializer: Vec::new(),
        body: Vec::new(),
    };
    push(&mut shape.body, dex.source_file(def)?.unwrap_or(""));
    if let Some(all) = dex.annotations(def) {
        for one in &all.class_annotations {
            write_annotation(&mut shape.body, dex, &one.annotation)?;
        }
        for (field, set) in &all.field_annotations {
            push(&mut shape.body, &dex.field_ref(*field)?.full_name());
            for one in set {
                write_annotation(&mut shape.body, dex, &one.annotation)?;
            }
        }
        for (method, set) in &all.method_annotations {
            push(&mut shape.body, &dex.method_ref(*method)?.full_name());
            for one in set {
                write_annotation(&mut shape.body, dex, &one.annotation)?;
            }
        }
        for (method, parameters) in &all.parameter_annotations {
            push(&mut shape.body, &dex.method_ref(*method)?.full_name());
            for set in parameters {
                push(&mut shape.body, "parameter");
                for one in set {
                    write_annotation(&mut shape.body, dex, &one.annotation)?;
                }
            }
        }
    }
    let Some(data) = dex.class_data(def)? else {
        return Ok(shape);
    };
    let values = dex.static_values(def)?.unwrap_or_default();
    for (index, field) in data.static_fields.iter().enumerate() {
        let name = dex.field_ref(field.field_idx)?.full_name();
        if let Some(value) = values.get(index) {
            push(&mut shape.initializer, &name);
            write_value(&mut shape.initializer, dex, value)?;
        }
        shape.fields.insert(name, field.access_flags);
    }
    for field in &data.instance_fields {
        let name = dex.field_ref(field.field_idx)?.full_name();
        shape.fields.insert(name, field.access_flags);
    }
    for method in data.direct_methods.iter().chain(&data.virtual_methods) {
        let name = dex.method_ref(method.method_idx)?.full_name();
        if method.code_off != 0 {
            let code = dex.code_item(method.code_off)?;
            push(&mut shape.body, &name);
            for (address, line) in dex.line_table(&code)? {
                shape.body.extend_from_slice(&address.to_le_bytes());
                shape.body.extend_from_slice(&line.to_le_bytes());
            }
            if name.contains(".<clinit>:") {
                write_code(&mut shape.initializer, dex, &code)?;
            } else {
                write_code(&mut shape.body, dex, &code)?;
            }
        }
        shape.methods.insert(name, method.access_flags);
    }
    Ok(shape)
}

fn push(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// Write the instructions with each index number replaced by the string, type,
/// field, method or prototype that it names.
fn write_code(out: &mut Vec<u8>, dex: &DexFile, code: &raydo_dex::code::CodeItem) -> DexResult<()> {
    for size in [code.registers_size, code.ins_size, code.outs_size] {
        out.extend_from_slice(&size.to_le_bytes());
    }
    let mut pc = 0;
    while pc < code.insns.len() {
        if raydo_dex::decode::payload_kind(&code.insns, pc).is_some() {
            let length = payload_len(&code.insns, pc)?;
            for unit in &code.insns[pc..pc + length] {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            pc += length;
            continue;
        }
        let instruction = decode(&code.insns, pc)?;
        let length = instruction.size_in_code_units();
        let indexed: &[usize] = match instruction.format {
            Format::F21c | Format::F22c | Format::F35c | Format::F3rc => &[1],
            Format::F31c => &[1, 2],
            Format::F45cc | Format::F4rcc => &[1, 3],
            _ => &[],
        };
        for (offset, unit) in code.insns[pc..pc + length].iter().enumerate() {
            if !indexed.contains(&offset) {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        if !indexed.is_empty() {
            let index = instruction.index;
            match instruction.opcode.byte() {
                0x1a | 0x1b => push(out, dex.string(index)?),
                0x1c | 0x1f | 0x20 | 0x22..=0x25 => push(out, dex.type_descriptor(index)?),
                0x52..=0x6d => push(out, &dex.field_ref(index)?.full_name()),
                0x6e..=0x72 | 0x74..=0x78 | 0xfa | 0xfb => {
                    push(out, &dex.method_ref(index)?.full_name())
                }
                0xfc | 0xfd => {
                    for value in dex.call_site(index)? {
                        write_value(out, dex, &value)?;
                    }
                }
                0xfe => write_method_handle(out, dex, index)?,
                0xff => write_proto(out, dex, index)?,
                _ => out.extend_from_slice(&index.to_le_bytes()),
            }
            if indexed.contains(&3) {
                write_proto(out, dex, instruction.index2)?;
            }
        }
        pc += length;
    }
    for item in &code.tries {
        out.extend_from_slice(&item.start_addr.to_le_bytes());
        out.extend_from_slice(&item.insn_count.to_le_bytes());
        let Some(handler) = code.handlers.get(item.handler_index) else {
            continue;
        };
        for one in &handler.handlers {
            push(out, dex.type_descriptor(one.type_idx)?);
            out.extend_from_slice(&one.addr.to_le_bytes());
        }
        out.extend_from_slice(&handler.catch_all_addr.unwrap_or(u32::MAX).to_le_bytes());
    }
    Ok(())
}

fn write_proto(out: &mut Vec<u8>, dex: &DexFile, index: u32) -> DexResult<()> {
    let proto = dex.proto(index)?;
    push(out, dex.type_descriptor(proto.return_type_idx)?);
    for parameter in &proto.parameters {
        push(out, dex.type_descriptor(*parameter)?);
    }
    Ok(())
}

fn write_method_handle(out: &mut Vec<u8>, dex: &DexFile, index: u32) -> DexResult<()> {
    let handle = dex.method_handle(index)?;
    let target = u32::from(handle.field_or_method_id);
    out.push(handle.handle_type as u8);
    if handle.handle_type < 4 {
        push(out, &dex.field_ref(target)?.full_name());
    } else {
        push(out, &dex.method_ref(target)?.full_name());
    }
    Ok(())
}

fn write_annotation(out: &mut Vec<u8>, dex: &DexFile, one: &EncodedAnnotation) -> DexResult<()> {
    push(out, dex.type_descriptor(one.type_idx)?);
    for element in &one.elements {
        push(out, dex.string(element.name_idx)?);
        write_value(out, dex, &element.value)?;
    }
    Ok(())
}

fn write_value(out: &mut Vec<u8>, dex: &DexFile, value: &EncodedValue) -> DexResult<()> {
    match value {
        EncodedValue::MethodType(index) => write_proto(out, dex, *index)?,
        EncodedValue::MethodHandle(index) => write_method_handle(out, dex, *index)?,
        EncodedValue::String(index) => push(out, dex.string(*index)?),
        EncodedValue::Type(index) => push(out, dex.type_descriptor(*index)?),
        EncodedValue::Field(index) | EncodedValue::Enum(index) => {
            push(out, &dex.field_ref(*index)?.full_name())
        }
        EncodedValue::Method(index) => push(out, &dex.method_ref(*index)?.full_name()),
        EncodedValue::Array(values) => {
            out.extend_from_slice(&(values.len() as u32).to_le_bytes());
            for one in values {
                write_value(out, dex, one)?;
            }
        }
        EncodedValue::Annotation(one) => write_annotation(out, dex, one)?,
        plain => push(out, &format!("{plain:?}")),
    }
    Ok(())
}

/// A copy of `dex` that defines only class `index`, as JVMTI wants it. The
/// definition moves to the first place, and the definitions and member lists of
/// the other classes become zeros, which the DEX verifier of ART accepts as
/// padding. Strings, types and code of the other classes stay.
fn single_class_dex(dex: &DexFile, index: usize) -> DexResult<Vec<u8>> {
    const CLASS_DEF_BYTES: usize = 32;
    const CLASS_DEFS: u16 = 0x0006;
    const CLASS_DATA: u16 = 0x2000;
    let header = dex.header();
    let mut bytes = dex.bytes().to_vec();
    let table = header.class_defs_off as usize;
    let item = table + index * CLASS_DEF_BYTES;
    bytes.copy_within(item..item + CLASS_DEF_BYTES, table);
    bytes[table + CLASS_DEF_BYTES..table + header.class_defs_size as usize * CLASS_DEF_BYTES]
        .fill(0);
    bytes[96..100].copy_from_slice(&1u32.to_le_bytes());
    let own_data = dex.class_defs()[index].class_data_off;
    for def in dex.class_defs() {
        if def.class_data_off != 0 && def.class_data_off != own_data {
            let start = def.class_data_off as usize;
            let end = class_data_end(dex, start)?;
            bytes[start..end].fill(0);
        }
    }
    let map = header.map_off as usize;
    let old_end = map + 4 + dex.map().len() * 12;
    let mut entries = dex.map().to_vec();
    entries.retain(|m| m.type_ != CLASS_DATA || own_data != 0);
    bytes[map..old_end].fill(0);
    bytes[map..map + 4].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    for (position, entry) in entries.iter_mut().enumerate() {
        match entry.type_ {
            CLASS_DEFS => entry.size = 1,
            CLASS_DATA => (entry.size, entry.offset) = (1, own_data),
            _ => {}
        }
        let at = map + 4 + position * 12;
        bytes[at..at + 2].copy_from_slice(&entry.type_.to_le_bytes());
        bytes[at + 4..at + 8].copy_from_slice(&entry.size.to_le_bytes());
        bytes[at + 8..at + 12].copy_from_slice(&entry.offset.to_le_bytes());
    }
    let signature = sha1(&bytes[32..]);
    bytes[12..32].copy_from_slice(&signature);
    let checksum = adler32(&bytes[12..]);
    bytes[8..12].copy_from_slice(&checksum.to_le_bytes());
    Ok(bytes)
}

/// The end offset of the `class_data_item` at `start`: four counts, then two
/// numbers for each field and three for each method.
fn class_data_end(dex: &DexFile, start: usize) -> DexResult<usize> {
    let reader = dex.reader();
    let mut at = start;
    let mut counts = [0u64; 4];
    for count in &mut counts {
        let (value, length) = reader.uleb128(at)?;
        *count = value;
        at += length;
    }
    for _ in 0..(counts[0] + counts[1]) * 2 + (counts[2] + counts[3]) * 3 {
        at += reader.uleb128(at)?.1;
    }
    Ok(at)
}

/// A structural change gives a class new method and field addresses. Native
/// code that keeps a `jmethodID` or `jfieldID` of the old ones would crash, so
/// a class whose name or member names occur in a native library of the app
/// starts the app again instead.
fn guard_native_ids(new: &Apk, changes: &mut Changes) {
    if !changes.classes.iter().any(|c| c.change == ClassChange::Structural) {
        return;
    }
    let mut strings: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut library = String::new();
    for lib in new.native_libs.values().flatten() {
        let path = format!("lib/{}/{}", lib.abi, lib.name);
        let Some(bytes) = new.entry_bytes(&path) else {
            continue;
        };
        strings.extend(
            bytes
                .split(|b| *b == 0)
                .filter(|s| s.len() > 2 && s.iter().all(|b| b.is_ascii_graphic()))
                .map(<[u8]>::to_vec),
        );
        library = path;
    }
    if strings.is_empty() {
        return;
    }
    for class in &mut changes.classes {
        if class.change != ClassChange::Structural {
            continue;
        }
        let Ok(dex) = DexFile::parse(class.dex.clone()) else {
            continue;
        };
        let mut names = vec![class.name.replace('.', "/")];
        if let Ok(Some(data)) = dex.class_data(&dex.class_defs()[0]) {
            for method in data.direct_methods.iter().chain(&data.virtual_methods) {
                if let Ok(method) = dex.method_ref(method.method_idx) {
                    names.push(method.name.to_string());
                }
            }
            for field in data.static_fields.iter().chain(&data.instance_fields) {
                if let Ok(field) = dex.field_ref(field.field_idx) {
                    names.push(field.name.to_string());
                }
            }
        }
        if let Some(name) = names
            .iter()
            .find(|n| !n.starts_with('<') && strings.contains(n.as_bytes()))
        {
            class.change = ClassChange::Restart(format!(
                "it got new members, and native code ({library}) can hold ids of {name}"
            ));
        }
    }
}

/// The reload state of one running Guest App Process.
pub struct Reloader {
    root: crate::ArtRoot,
    /// Host path of the APK that the guest runs now.
    current: PathBuf,
    /// The app's data directory on the Host.
    app_dir: PathBuf,
    package: String,
    count: u32,
    redefined_bytes: u64,
}

impl Reloader {
    pub fn new(root: crate::ArtRoot, installed: PathBuf, app_dir: PathBuf, package: String) -> Self {
        Self {
            root,
            current: installed,
            app_dir,
            package,
            count: 0,
            redefined_bytes: 0,
        }
    }

    /// Compare the new APK with the running one.
    pub fn compare(&self, new: &Path) -> std::result::Result<Changes, (&'static str, String)> {
        let open = |path: &Path| {
            Apk::open(path).map_err(|e| ("INVALID_APK", format!("{}: {e}", path.display())))
        };
        let mut changes = compare(&open(&self.current)?, &open(new)?)?;
        let bytes: u64 = changes.classes.iter().map(|c| c.dex.len() as u64).sum();
        if self.redefined_bytes + bytes > MAX_REDEFINED_BYTES {
            changes.restart.get_or_insert_with(|| {
                format!(
                    "the redefined classes of this process would use more than {} MiB",
                    MAX_REDEFINED_BYTES >> 20
                )
            });
        }
        Ok(changes)
    }

    /// Write the new APK, the agent and the class files where the guest reads
    /// them. Returns the guest path of the directory. The files are read-only:
    /// ART refuses a DEX file that the app can write.
    pub fn stage(&mut self, new: &Path, changes: &Changes) -> Result<String> {
        use std::fmt::Write as _;
        use std::os::unix::fs::PermissionsExt;
        let base = self.app_dir.join(STAGE_DIR);
        if self.count == 0 {
            remove_dir(&base)?;
        }
        self.count += 1;
        let dir = base.join(self.count.to_string());
        fs::create_dir_all(&dir)?;
        let name = self
            .current
            .file_name()
            .ok_or_else(|| Error::Layout("the installed APK has no file name".into()))?
            .to_owned();
        let mut plan = format!("apk {}\n", name.to_string_lossy());
        for (index, class) in changes.classes.iter().enumerate() {
            let file = format!("{index}.dex");
            fs::write(dir.join(&file), &class.dex)?;
            let change = match &class.change {
                ClassChange::Body => "body",
                ClassChange::Structural => "structural",
                ClassChange::Restart(why) => why,
            };
            let _ = writeln!(plan, "class {} {file} {change}", class.name);
        }
        fs::write(dir.join("plan.txt"), plan)?;
        if !changes.classes.is_empty() {
            crate::app::build_hot_reload_agent(&dir)?;
        }
        fs::copy(new, dir.join(&name))?;
        for file in fs::read_dir(&dir)? {
            fs::set_permissions(file?.path(), fs::Permissions::from_mode(0o444))?;
        }
        Ok(format!(
            "/data/app-data/{}/{STAGE_DIR}/{}",
            self.package, self.count
        ))
    }

    /// The guest runs the staged APK now: drop the files of the reload before.
    pub fn commit(&mut self, changes: &Changes) -> Result<()> {
        let base = self.app_dir.join(STAGE_DIR);
        let name = self.current.file_name().unwrap_or_default().to_owned();
        self.current = base.join(self.count.to_string()).join(name);
        self.redefined_bytes += changes.classes.iter().map(|c| c.dex.len() as u64).sum::<u64>();
        remove_dir(&base.join((self.count - 1).to_string()))
    }
}

fn remove_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Outcome = std::result::Result<Changes, (&'static str, String)>;

    /// Compare two fixture APKs. `None` is a counted skip.
    fn compare_builds(old: &str, new: &str) -> Option<Outcome> {
        let open = |name: &str| {
            let path = raydo_test_support::repo_root().join(format!("fixtures/build/apps/{name}.apk"));
            raydo_test_support::require_prereq(
                path.exists(),
                "hot_reload compare",
                &format!("{name}.apk is missing: run RAYDO_APP_ONLY=hot-reload (and hello-views) tools/build/build-apps.sh"),
            )?;
            Some(Apk::open(&path).unwrap())
        };
        Some(compare(&open(old)?, &open(new)?))
    }

    fn assert_changes(old: &str, new: &str, classes: &[(&str, ClassChange)], added: usize, resources: bool) {
        let Some(outcome) = compare_builds(old, new) else { return };
        let changes = outcome.unwrap();
        let found: Vec<(&str, ClassChange)> = changes
            .classes
            .iter()
            .map(|c| (c.name.as_str(), c.change.clone()))
            .collect();
        assert_eq!(found, classes, "{old} -> {new}");
        assert_eq!(changes.classes_added, added, "{old} -> {new}");
        assert_eq!(changes.resources_changed > 0, resources, "{old} -> {new}");
        assert_eq!(changes.restart, None, "{old} -> {new}");
        for class in &changes.classes {
            let dex = DexFile::parse(class.dex.clone()).unwrap();
            assert_eq!(dex.class_defs().len(), 1);
            let descriptor = dex.type_descriptor(dex.class_defs()[0].class_idx).unwrap();
            assert_eq!(java_name(descriptor), class.name);
        }
    }

    const GREETER: &str = "dev.acos.fixtures.hotreload.Greeter";

    #[test]
    fn a_compare_names_each_kind_of_change() {
        assert_changes("hot-reload-base", "hot-reload-base", &[], 0, false);
        assert_changes("hot-reload-base", "hot-reload-body", &[(GREETER, ClassChange::Body)], 0, false);
        assert_changes("hot-reload-base", "hot-reload-members", &[(GREETER, ClassChange::Structural)], 1, false);
        assert_changes("hot-reload-base", "hot-reload-resources", &[], 0, true);
        assert_changes("hot-reload-base", "hot-reload-all", &[(GREETER, ClassChange::Structural)], 1, true);
    }

    #[test]
    fn a_removed_member_and_a_changed_manifest_start_the_app_again() {
        if let Some(outcome) = compare_builds("hot-reload-members", "hot-reload-body") {
            let changes = outcome.unwrap();
            assert!(
                matches!(&changes.classes[0].change, ClassChange::Restart(why) if why.contains("was removed")),
                "{:?}", changes.classes[0].change
            );
        }
        if let Some(outcome) = compare_builds("hot-reload-base", "hot-reload-manifest") {
            assert_eq!(outcome.unwrap().restart.as_deref(), Some("AndroidManifest.xml changed"));
        }
    }

    #[test]
    fn another_signer_or_package_is_refused() {
        for (new, code) in [
            ("hot-reload-other-signer", "SIGNATURE_MISMATCH"),
            ("hello-views", "PACKAGE_MISMATCH"),
        ] {
            if let Some(outcome) = compare_builds("hot-reload-base", new) {
                assert_eq!(outcome.unwrap_err().0, code);
            }
        }
    }

    #[test]
    fn a_loaded_class_takes_only_changes_that_art_supports() {
        let class = |header: &str, fields: &[(&str, u32)], initializer: &[u8], body: &[u8]| Shape {
            header: header.into(),
            fields: fields.iter().map(|(name, flags)| (name.to_string(), *flags)).collect(),
            methods: BTreeMap::new(),
            initializer: initializer.to_vec(),
            body: body.to_vec(),
        };
        let old = class("A", &[("f", 1)], b"i", b"b");
        assert_eq!(class_change(&old, &class("A", &[("f", 1)], b"i", b"c")), ClassChange::Body);
        assert_eq!(
            class_change(&old, &class("A", &[("f", 1), ("g", 1)], b"i", b"b")),
            ClassChange::Structural
        );
        for (new, why) in [
            (class("B", &[("f", 1)], b"i", b"b"), "superclass"),
            (class("A", &[], b"i", b"b"), "field f was removed"),
            (class("A", &[("f", 2)], b"i", b"b"), "modifiers of the field f"),
            (class("A", &[("f", 1)], b"j", b"b"), "static initializer"),
        ] {
            let change = class_change(&old, &new);
            assert!(matches!(&change, ClassChange::Restart(r) if r.contains(why)), "{change:?}");
        }
    }
}
