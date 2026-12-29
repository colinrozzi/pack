//! Reading a guest's globals from the host.
//!
//! An engine gives the host only what a module exports, and a guest rarely exports
//! its globals: Granite, which keeps its state in them, exports none. So a backend
//! compiles [`expose`]`(wasm)` in place of the wasm it is given: the same module, with
//! one more export for each global. The export's name says which global it is
//! ([`Exposed`]), so the live instance is all that's needed to read them. Those exports
//! are the backend's own business: it leaves them out of `export_names`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

use wasmparser::{
    BinaryReaderError, Encoding, ExternalKind, GlobalType, KnownCustom, Name, Parser, Payload,
    TypeRef,
};

/// A guest's global, and its value when it was read.
#[derive(Debug, Clone, PartialEq)]
pub struct Global {
    /// Its index in the module.
    pub index: u32,
    /// The name it is exported by, or else the one in the module's debug names, if
    /// they were kept. Debug names needn't be unique: in a composite, each component
    /// can have a `__stack_pointer`.
    pub name: Option<String>,
    pub mutable: bool,
    pub value: GlobalValue,
}

/// The value of a [`Global`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum GlobalValue {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    /// A value that isn't read, such as a reference: its wasm type.
    Other(String),
}

/// How the names of the exports that [`expose`] adds start. A guest has no reason to
/// use such a name; one that does fails to compile, for exporting it twice.
const PREFIX: &str = "\0packr.global\0";

/// Engines refuse names over 100,000 bytes. A global with a debug name near that has
/// none here.
const MAX_NAME: usize = 50_000;

const EXPORT_SECTION: u8 = 7;
const GLOBAL_KIND: u8 = 3;

/// What the name of an export added by [`expose`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    pub index: u32,
    pub name: Option<String>,
    pub mutable: bool,
    /// The global's type, as in the text format: `i32`.
    pub ty: String,
    /// How many bytes later the module's code is than in the wasm given to [`expose`].
    /// A backend takes this off the offsets it reports.
    pub shift: usize,
}

impl Exposed {
    /// Read an export's name: `None` for an export of the guest's own.
    pub fn parse(export: &str) -> Option<Self> {
        let mut fields = export.strip_prefix(PREFIX)?.splitn(5, '\0');
        Some(Exposed {
            shift: usize::from_str_radix(fields.next()?, 16).ok()?,
            index: fields.next()?.parse().ok()?,
            mutable: fields.next()? == "mut",
            ty: fields.next()?.to_string(),
            name: fields.next().map(String::from),
        })
    }

    /// The shift is written at a fixed width: it depends on how long the names are.
    fn export_name(&self) -> String {
        let mutable = if self.mutable { "mut" } else { "const" };
        let mut export = format!(
            "{PREFIX}{:08x}\0{}\0{mutable}\0{}",
            self.shift, self.index, self.ty
        );
        if let Some(name) = &self.name {
            export.push('\0');
            export.push_str(name);
        }
        export
    }
}

/// The module with an export added for each of its globals. Bytes that can't be read
/// as a module come back as they are, for the engine to judge.
pub fn expose(wasm: &[u8]) -> Cow<'_, [u8]> {
    let Ok(Some(mut layout)) = Layout::read(wasm) else {
        return Cow::Borrowed(wasm);
    };
    if layout.globals.is_empty() {
        return Cow::Borrowed(wasm);
    }

    // Everything added comes before the code, so the code moves by all of it.
    let shift = layout.export_section().len() - layout.exports_at.len();
    for global in &mut layout.globals {
        global.shift = shift;
    }

    let mut out = Vec::with_capacity(wasm.len() + shift);
    out.extend_from_slice(&wasm[..layout.exports_at.start]);
    out.extend_from_slice(&layout.export_section());
    out.extend_from_slice(&wasm[layout.exports_at.end..]);
    Cow::Owned(out)
}

/// What [`expose`] needs to know of a module.
struct Layout<'a> {
    globals: Vec<Exposed>,
    /// The export section with its header, or, if there is none, the empty range where
    /// it belongs.
    exports_at: Range<usize>,
    export_count: u32,
    /// The guest's own exports, encoded.
    exports: &'a [u8],
}

impl<'a> Layout<'a> {
    /// `None` if the bytes are a component.
    fn read(wasm: &'a [u8]) -> Result<Option<Self>, BinaryReaderError> {
        let mut types: Vec<GlobalType> = Vec::new();
        let mut names: HashMap<u32, String> = HashMap::new();
        let mut export_names: HashMap<u32, String> = HashMap::new();
        let mut exports_at = None;
        let mut export_count = 0;
        let mut exports: &[u8] = &[];
        // Where the previous section ended, so where this one's header starts.
        let mut end = 0;

        for payload in Parser::new(0).parse_all(wasm) {
            let payload = payload?;
            match &payload {
                Payload::Version {
                    encoding, range, ..
                } => {
                    if *encoding != Encoding::Module {
                        return Ok(None);
                    }
                    end = range.end;
                }
                Payload::ImportSection(section) => {
                    for import in section.clone() {
                        if let TypeRef::Global(ty) = import?.ty {
                            types.push(ty);
                        }
                    }
                }
                Payload::GlobalSection(section) => {
                    for global in section.clone() {
                        types.push(global?.ty);
                    }
                }
                Payload::ExportSection(section) => {
                    for export in section.clone() {
                        let export = export?;
                        if export.kind == ExternalKind::Global {
                            export_names
                                .entry(export.index)
                                .or_insert_with(|| export.name.to_string());
                        }
                    }
                    let range = section.range();
                    export_count = section.count();
                    exports = after_leb(&wasm[range.clone()]);
                    exports_at = Some(end..range.end);
                }
                // The sections that come after the exports: start, elements, data
                // count, code, data.
                Payload::StartSection { .. }
                | Payload::ElementSection(_)
                | Payload::DataCountSection { .. }
                | Payload::CodeSectionStart { .. }
                | Payload::DataSection(_) => {
                    exports_at.get_or_insert(end..end);
                }
                Payload::CustomSection(section) => {
                    if let KnownCustom::Name(section) = section.as_known() {
                        // Debug names are a help, not a part of the module: read what
                        // can be read.
                        for part in section.into_iter().map_while(Result::ok) {
                            if let Name::Global(map) = part {
                                names.extend(
                                    map.into_iter()
                                        .map_while(Result::ok)
                                        .map(|naming| (naming.index, naming.name.to_string())),
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
            if let Some((_, range)) = payload.as_section() {
                end = range.end;
            }
        }

        let globals = (0..)
            .zip(types)
            .map(|(index, ty)| Exposed {
                index,
                name: export_names
                    .remove(&index)
                    .or_else(|| names.remove(&index))
                    .filter(|name| name.len() <= MAX_NAME),
                mutable: ty.mutable,
                ty: ty.content_type.to_string(),
                shift: 0,
            })
            .collect();
        Ok(Some(Layout {
            globals,
            exports_at: exports_at.unwrap_or(end..end),
            export_count,
            exports,
        }))
    }

    /// The export section, header included, with the globals after the guest's own.
    fn export_section(&self) -> Vec<u8> {
        let mut body = Vec::new();
        push_leb(&mut body, self.export_count as usize + self.globals.len());
        body.extend_from_slice(self.exports);
        for global in &self.globals {
            let name = global.export_name();
            push_leb(&mut body, name.len());
            body.extend_from_slice(name.as_bytes());
            body.push(GLOBAL_KIND);
            push_leb(&mut body, global.index as usize);
        }
        let mut section = vec![EXPORT_SECTION];
        push_leb(&mut section, body.len());
        section.extend(body);
        section
    }
}

fn push_leb(out: &mut Vec<u8>, mut n: usize) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// The bytes after the LEB128 number they start with.
fn after_leb(bytes: &[u8]) -> &[u8] {
    let last = bytes.iter().position(|byte| byte & 0x80 == 0);
    &bytes[last.map_or(bytes.len(), |last| last + 1)..]
}
