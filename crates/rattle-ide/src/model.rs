//! Plain data produced by indexing one file. Nothing here holds a syntax
//! tree, so values are `Send + Sync` and cheap to share between snapshots.

use std::sync::Arc;

/// "No index" in the `u32` links of this module.
pub const NONE: u32 = u32::MAX;

/// A byte range in a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: u32, end: u32) -> Span {
        Span { start, end }
    }
    pub fn contains(&self, offset: u32) -> bool {
        self.start <= offset && offset <= self.end
    }
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
    pub fn encloses(&self, other: Span) -> bool {
        self.start <= other.start && other.end <= self.end
    }
}

/// A file known to the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub u32);

/// A definition: a file and an index into [`FileIndex::defs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DefId {
    pub file: FileId,
    pub idx: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ext {
    /// A `.rt` file.
    Rt,
    /// A `.rs` file of the Rust dialect.
    Rs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DefKind {
    Module,
    Struct,
    Enum,
    Trait,
    TypeAlias,
    Fn,
    Const,
    Static,
    Variant,
    Field,
    Impl,
    Macro,
    Ghost,
    ExternCrate,
    Local,
    Param,
    TypeParam,
    ConstParam,
    Label,
}

impl DefKind {
    /// Kinds that are local to a body or an item header and never indexed globally.
    pub fn is_local(self) -> bool {
        matches!(
            self,
            DefKind::Local
                | DefKind::Param
                | DefKind::TypeParam
                | DefKind::ConstParam
                | DefKind::Label
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Vis {
    Private,
    /// `pub(crate)`, `pub(super)`, `pub(in ..)`: treated as visible everywhere.
    Restricted,
    Public,
}

/// The namespaces, as a bit set.
pub mod ns {
    pub const TYPES: u8 = 1;
    pub const VALUES: u8 = 2;
    pub const MACROS: u8 = 4;
    pub const ALL: u8 = 7;
}

pub mod flags {
    /// The root module of a file (definition 0).
    pub const FILE_ROOT: u16 = 1;
    /// An associated item, a variant or a field: not in any scope's name table.
    pub const MEMBER: u16 = 2;
    /// `mod name;`
    pub const OUT_OF_LINE: u16 = 4;
    /// A struct that is also a value: tuple or unit.
    pub const VALUE_CTOR: u16 = 8;
    /// A `macro_rules!` with `#[macro_export]`.
    pub const EXPORTED: u16 = 16;
    /// A module marked `#[lang = "prelude"]`.
    pub const PRELUDE: u16 = 32;
    /// An item with a `#[derive(..)]` attribute.
    pub const HAS_DERIVE: u16 = 64;
}

#[derive(Clone, Debug)]
pub struct Def {
    pub kind: DefKind,
    pub vis: Vis,
    /// The name; empty for impls and the file root.
    pub name: Span,
    /// The whole item, attributes included.
    pub range: Span,
    /// The signature: from the first token after the attributes to the start of the
    /// body, field list or first contract clause.
    pub sig: Span,
    /// The container: module, impl, trait, enum, struct, function; [`NONE`] for the file root.
    pub parent: u32,
    /// The item scope this definition is written in.
    pub scope: u32,
    pub first_child: u32,
    pub last_child: u32,
    pub next: u32,
    /// For an inline module, its scope.
    pub body_scope: u32,
    pub flags: u16,
}

impl Def {
    pub fn has(&self, f: u16) -> bool {
        self.flags & f != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Module,
    Block,
}

#[derive(Clone, Debug)]
pub struct Scope {
    pub kind: ScopeKind,
    pub parent: u32,
    /// The module definition, or the function whose body has the block.
    pub owner: u32,
    /// An item-position macro call is in this scope.
    pub incomplete_macro: bool,
    /// An item in this scope derives something.
    pub incomplete_derive: bool,
    pub span: Span,
}

impl Scope {
    pub fn incomplete(&self) -> bool {
        self.incomplete_macro || self.incomplete_derive
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathCtx {
    Use,
    Expr,
    Type,
    Pat,
    Macro,
    RecordLit,
    RecordPat,
    Other,
}

#[derive(Clone, Debug)]
pub struct PathRec {
    /// The segments' refs, outermost first.
    pub segs: Vec<u32>,
    /// Starts with `::`.
    pub global: bool,
    /// Starts with `<T as Trait>`: only the segments after it are listed.
    pub qualified: bool,
    pub scope: u32,
    /// The innermost impl, trait, struct or enum (for `Self`).
    pub ctx_def: u32,
    pub ctx: PathCtx,
    /// The namespaces the last segment may be in.
    pub ns: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    /// A segment of a path.
    Path,
    /// `x.name`
    Field,
    /// `x.name(..)`
    Method,
    /// `S { name: .. }` or `S { name }`: `aux` is the path of `S`.
    RecordField,
    /// A single name in a pattern that may be a constant or a unit variant.
    IdentPat,
    /// `break 'label`
    Label,
}

pub mod ref_flags {
    /// The callee of a call or the name of a method call.
    pub const CALL: u8 = 1;
}

#[derive(Clone, Debug)]
pub struct Ref {
    pub span: Span,
    pub kind: RefKind,
    pub path: u32,
    pub seg: u16,
    /// A local definition this ref was bound to while indexing.
    pub local: u32,
    pub aux: u32,
    pub scope: u32,
    pub flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportKind {
    /// `use a::b;` or `use a::b as c;`
    Single,
    /// `use a::*;`
    Glob,
    /// `use a::{self}` binds `a`.
    SelfImport,
}

#[derive(Clone, Debug)]
pub struct Import {
    pub scope: u32,
    pub vis: Vis,
    pub path: u32,
    pub kind: ImportKind,
    /// The name after `as`; `None` when there is none.
    pub alias: Option<Span>,
    /// `as _`
    pub underscore: bool,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MentionKind {
    /// Inside a macro call, an attribute or a `macro_rules!`.
    TokenTree,
    /// Inside a contract clause, a `ghost` item or `prove!`.
    Contract,
}

#[derive(Clone, Copy, Debug)]
pub struct Mention {
    pub span: Span,
    pub kind: MentionKind,
}

#[derive(Clone, Debug)]
pub struct ModDecl {
    /// The `mod name;` definition.
    pub def: u32,
    /// `#[path = ".."]`, honoured for `.rs` files only.
    pub path_attr: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ImplInfo {
    pub def: u32,
    pub self_path: u32,
    pub trait_path: u32,
}

/// Everything the workspace needs to know about one file.
#[derive(Debug)]
pub struct FileIndex {
    pub text: Arc<str>,
    pub ext: Ext,
    pub errors: Vec<(Span, String)>,
    pub defs: Vec<Def>,
    pub scopes: Vec<Scope>,
    pub imports: Vec<Import>,
    pub paths: Vec<PathRec>,
    pub refs: Vec<Ref>,
    /// Indices into `refs`, ordered by position.
    pub ref_order: Vec<u32>,
    pub mentions: Vec<Mention>,
    pub mod_decls: Vec<ModDecl>,
    pub impls: Vec<ImplInfo>,
    /// Contract clauses of functions: the function and the clause's range.
    pub contracts: Vec<(u32, Span)>,
    /// The nesting was too deep to index completely.
    pub depth_capped: bool,
    /// Hash of everything other files can depend on: names, imports, nesting.
    pub skeleton: u64,
}

impl FileIndex {
    pub fn slice(&self, s: Span) -> &str {
        self.text
            .get(s.start as usize..s.end as usize)
            .unwrap_or("")
    }

    pub fn def_name(&self, idx: u32) -> &str {
        self.defs
            .get(idx as usize)
            .map(|d| self.slice(d.name))
            .unwrap_or("")
    }

    pub fn ref_name(&self, r: &Ref) -> &str {
        self.slice(r.span)
    }

    /// The children of a definition, in order.
    pub fn children(&self, idx: u32) -> impl Iterator<Item = u32> + '_ {
        let mut cur = self
            .defs
            .get(idx as usize)
            .map(|d| d.first_child)
            .unwrap_or(NONE);
        std::iter::from_fn(move || {
            if cur == NONE {
                return None;
            }
            let out = cur;
            cur = self.defs.get(cur as usize).map(|d| d.next).unwrap_or(NONE);
            Some(out)
        })
    }

    /// The refs whose span contains `offset`.
    pub fn refs_at(&self, offset: u32) -> Vec<u32> {
        let order = &self.ref_order;
        let upper = order.partition_point(|&i| self.refs[i as usize].span.start <= offset);
        let mut out = Vec::new();
        for k in (upper.saturating_sub(8)..upper).rev() {
            if self.refs[order[k] as usize].span.end >= offset {
                out.push(order[k]);
            }
        }
        out
    }

    /// The definition whose name contains `offset`.
    pub fn def_name_at(&self, offset: u32) -> Option<u32> {
        let mut best: Option<u32> = None;
        for (i, d) in self.defs.iter().enumerate() {
            if !d.name.is_empty() && d.name.contains(offset) {
                best = Some(i as u32);
                break;
            }
        }
        best
    }
}
