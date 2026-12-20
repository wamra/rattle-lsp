//! A small typed view over the syntax tree.
//!
//! Each struct wraps a [`SyntaxNode`] of one kind and offers accessors that find
//! its children. Nothing is cached; all accessors are cheap tree walks.

use crate::syntax_kind::SyntaxKind::{self, *};
use crate::{SyntaxNode, SyntaxToken};

/// A typed node.
pub trait AstNode: Sized {
    /// Whether a node of `kind` can be wrapped by this type.
    fn can_cast(kind: SyntaxKind) -> bool;
    /// Wraps `node` if its kind fits.
    fn cast(node: SyntaxNode) -> Option<Self>;
    /// The wrapped node.
    fn syntax(&self) -> &SyntaxNode;
}

fn child<N: AstNode>(parent: &SyntaxNode) -> Option<N> {
    parent.children().find_map(N::cast)
}

fn children<N: AstNode>(parent: &SyntaxNode) -> impl Iterator<Item = N> {
    parent.children().filter_map(N::cast)
}

fn token(parent: &SyntaxNode, kind: SyntaxKind) -> Option<SyntaxToken> {
    parent
        .children_with_tokens()
        .filter_map(rowan::NodeOrToken::into_token)
        .find(|t| t.kind() == kind)
}

macro_rules! ast_node {
    ($(#[$doc:meta])* $name:ident, $kind:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct $name(SyntaxNode);

        impl AstNode for $name {
            fn can_cast(kind: SyntaxKind) -> bool {
                kind == $kind
            }
            fn cast(node: SyntaxNode) -> Option<Self> {
                Self::can_cast(node.kind()).then(|| $name(node))
            }
            fn syntax(&self) -> &SyntaxNode {
                &self.0
            }
        }
    };
}

/// A node of any of several kinds.
macro_rules! ast_enum {
    ($(#[$doc:meta])* $name:ident { $($variant:ident($kind:ident)),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant($variant)),*
        }

        impl AstNode for $name {
            fn can_cast(kind: SyntaxKind) -> bool {
                matches!(kind, $($kind)|*)
            }
            fn cast(node: SyntaxNode) -> Option<Self> {
                match node.kind() {
                    $($kind => Some($name::$variant($variant(node))),)*
                    _ => None,
                }
            }
            fn syntax(&self) -> &SyntaxNode {
                match self {
                    $($name::$variant(it) => &it.0),*
                }
            }
        }
    };
}

/// Defines a node type that wraps nodes of any of several kinds, and tells
/// them apart by [`SyntaxNode::kind`].
macro_rules! ast_any {
    ($(#[$doc:meta])* $name:ident { $($kind:ident),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct $name(SyntaxNode);

        impl AstNode for $name {
            fn can_cast(kind: SyntaxKind) -> bool {
                matches!(kind, $($kind)|*)
            }
            fn cast(node: SyntaxNode) -> Option<Self> {
                Self::can_cast(node.kind()).then(|| $name(node))
            }
            fn syntax(&self) -> &SyntaxNode {
                &self.0
            }
        }

        impl $name {
            /// The kind of the wrapped node.
            pub fn kind(&self) -> SyntaxKind {
                self.0.kind()
            }
        }
    };
}

// ---- the file and its items ----

ast_node!(
    /// The root of a file.
    SourceFile,
    SOURCE_FILE
);
ast_node!(
    /// `fn name(params) -> T clauses { body }`, in any position.
    Fn,
    FN
);
ast_node!(Struct, STRUCT);
ast_node!(Enum, ENUM);
ast_node!(Trait, TRAIT);
ast_node!(Impl, IMPL);
ast_node!(TypeAlias, TYPE_ALIAS);
ast_node!(Const, CONST);
ast_node!(Static, STATIC);
ast_node!(
    /// `mod name;` or `mod name { items }`.
    Module,
    MODULE
);
ast_node!(
    /// `use tree;`
    Use,
    USE
);
ast_node!(UseTree, USE_TREE);
ast_node!(UseTreeList, USE_TREE_LIST);
ast_node!(Rename, RENAME);
ast_node!(ExternCrate, EXTERN_CRATE);
ast_node!(ExternBlock, EXTERN_BLOCK);
ast_node!(
    /// `macro_rules! name { .. }`
    MacroRules,
    MACRO_RULES
);
ast_node!(
    /// `path!(..)` in any position.
    MacroCall,
    MACRO_CALL
);
ast_node!(TokenTree, TOKEN_TREE);
ast_node!(
    /// `ghost name: { .. } = { .. };`
    GhostItem,
    GHOST_ITEM
);
ast_node!(
    /// `ghost { .. };`
    GhostUse,
    GHOST_USE
);
ast_node!(Attr, ATTR);
ast_node!(Visibility, VISIBILITY);
ast_node!(ItemList, ITEM_LIST);
ast_node!(AssocItemList, ASSOC_ITEM_LIST);

ast_enum!(
    /// Any item.
    Item {
        Fn(FN),
        Struct(STRUCT),
        Enum(ENUM),
        Trait(TRAIT),
        Impl(IMPL),
        TypeAlias(TYPE_ALIAS),
        Const(CONST),
        Static(STATIC),
        Module(MODULE),
        Use(USE),
        ExternCrate(EXTERN_CRATE),
        ExternBlock(EXTERN_BLOCK),
        MacroRules(MACRO_RULES),
        MacroCall(MACRO_CALL),
        GhostItem(GHOST_ITEM),
        GhostUse(GHOST_USE),
    }
);

impl SourceFile {
    /// A file with no items.
    pub(crate) fn empty() -> SourceFile {
        let green = rowan::GreenNode::new(SOURCE_FILE.into(), std::iter::empty());
        SourceFile(SyntaxNode::new_root(green))
    }

    /// The top-level items.
    pub fn items(&self) -> impl Iterator<Item = Item> {
        children(&self.0)
    }
}

impl Module {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    /// The items of `mod name { .. }`; `None` for `mod name;`.
    pub fn item_list(&self) -> Option<ItemList> {
        child(&self.0)
    }
    pub fn visibility(&self) -> Option<Visibility> {
        child(&self.0)
    }
}

impl ItemList {
    pub fn items(&self) -> impl Iterator<Item = Item> {
        children(&self.0)
    }
}

impl AssocItemList {
    pub fn items(&self) -> impl Iterator<Item = Item> {
        children(&self.0)
    }
}

impl Use {
    pub fn use_tree(&self) -> Option<UseTree> {
        child(&self.0)
    }
    pub fn visibility(&self) -> Option<Visibility> {
        child(&self.0)
    }
}

impl UseTree {
    /// The path before `::{..}`, `::*`, `as` or the end.
    pub fn path(&self) -> Option<Path> {
        child(&self.0)
    }
    pub fn use_tree_list(&self) -> Option<UseTreeList> {
        child(&self.0)
    }
    pub fn rename(&self) -> Option<Rename> {
        child(&self.0)
    }
    /// Whether the tree ends in `*`.
    pub fn is_glob(&self) -> bool {
        token(&self.0, STAR).is_some()
    }
}

impl UseTreeList {
    pub fn use_trees(&self) -> impl Iterator<Item = UseTree> {
        children(&self.0)
    }
}

impl Rename {
    /// The new name; `None` for `as _`.
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
}

impl ExternCrate {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
}

impl ExternBlock {
    pub fn assoc_item_list(&self) -> Option<AssocItemList> {
        child(&self.0)
    }
}

impl MacroRules {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn token_tree(&self) -> Option<TokenTree> {
        child(&self.0)
    }
}

impl MacroCall {
    pub fn path(&self) -> Option<Path> {
        child(&self.0)
    }
    /// The arguments, unless this is a `prove! { .. }` (whose body is AnTT).
    pub fn token_tree(&self) -> Option<TokenTree> {
        child(&self.0)
    }
    pub fn contract_body(&self) -> Option<ContractBody> {
        child(&self.0)
    }
}

impl GhostItem {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    /// The AnTT bodies: the type after `:` and the value after `=`.
    pub fn bodies(&self) -> impl Iterator<Item = ContractBody> {
        children(&self.0)
    }
}

impl GhostUse {
    pub fn body(&self) -> Option<ContractBody> {
        child(&self.0)
    }
}

impl Attr {
    pub fn path(&self) -> Option<Path> {
        child(&self.0)
    }
    /// Whether it is `#![..]`.
    pub fn is_inner(&self) -> bool {
        token(&self.0, BANG).is_some()
    }
}

// ---- functions ----

ast_node!(ParamList, PARAM_LIST);
ast_node!(
    /// A parameter that is a pattern with an optional type.
    Param,
    PARAM
);
ast_node!(
    /// `self`, `mut self`, `&self`, `&mut self`, `&'a self`, `self: Type`.
    SelfParam,
    SELF_PARAM
);
ast_node!(
    /// `-> Type`
    RetType,
    RET_TYPE
);
ast_node!(
    /// `requires { .. }`, `ensures name { .. }`, `ghost x: { .. }`, ...
    ContractClause,
    CONTRACT_CLAUSE
);
ast_node!(
    /// The AnTT text `{ .. }` of a contract clause.
    ContractBody,
    CONTRACT_BODY
);
ast_node!(BlockExpr, BLOCK_EXPR);

impl Fn {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn attrs(&self) -> impl Iterator<Item = Attr> {
        children(&self.0)
    }
    pub fn visibility(&self) -> Option<Visibility> {
        child(&self.0)
    }
    pub fn generic_param_list(&self) -> Option<GenericParamList> {
        child(&self.0)
    }
    pub fn param_list(&self) -> Option<ParamList> {
        child(&self.0)
    }
    pub fn ret_type(&self) -> Option<RetType> {
        child(&self.0)
    }
    pub fn where_clause(&self) -> Option<WhereClause> {
        child(&self.0)
    }
    pub fn contract_clauses(&self) -> impl Iterator<Item = ContractClause> {
        children(&self.0)
    }
    /// The body; `None` for a declaration ending in `;`.
    pub fn body(&self) -> Option<BlockExpr> {
        child(&self.0)
    }
}

impl ParamList {
    pub fn self_param(&self) -> Option<SelfParam> {
        child(&self.0)
    }
    pub fn params(&self) -> impl Iterator<Item = Param> {
        children(&self.0)
    }
}

impl Param {
    pub fn pat(&self) -> Option<Pat> {
        child(&self.0)
    }
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

impl SelfParam {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

impl RetType {
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

impl ContractClause {
    /// The word that starts the clause: `requires`, `ensures`, `ghost`, `for`,
    /// `always`, `canceled`, `spec`, ...
    pub fn keyword(&self) -> Option<SyntaxToken> {
        self.0
            .children_with_tokens()
            .filter_map(rowan::NodeOrToken::into_token)
            .find(|t| !t.kind().is_trivia())
    }
    /// The name after the keyword, as in `ensures name { .. }`.
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn body(&self) -> Option<ContractBody> {
        child(&self.0)
    }
}

impl ContractBody {
    /// The text between the braces.
    pub fn inner_text(&self) -> String {
        let text = self.0.text().to_string();
        let inner = text.strip_prefix('{').unwrap_or(&text);
        inner.strip_suffix('}').unwrap_or(inner).to_string()
    }
}

impl BlockExpr {
    pub fn statements(&self) -> impl Iterator<Item = SyntaxNode> {
        self.0.children()
    }
}

// ---- types with members ----

ast_node!(RecordFieldList, RECORD_FIELD_LIST);
ast_node!(RecordField, RECORD_FIELD);
ast_node!(TupleFieldList, TUPLE_FIELD_LIST);
ast_node!(TupleField, TUPLE_FIELD);
ast_node!(VariantList, VARIANT_LIST);
ast_node!(Variant, VARIANT);

impl Struct {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn generic_param_list(&self) -> Option<GenericParamList> {
        child(&self.0)
    }
    pub fn record_field_list(&self) -> Option<RecordFieldList> {
        child(&self.0)
    }
    pub fn tuple_field_list(&self) -> Option<TupleFieldList> {
        child(&self.0)
    }
}

impl RecordFieldList {
    pub fn fields(&self) -> impl Iterator<Item = RecordField> {
        children(&self.0)
    }
}

impl RecordField {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

impl TupleFieldList {
    pub fn fields(&self) -> impl Iterator<Item = TupleField> {
        children(&self.0)
    }
}

impl TupleField {
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

impl Enum {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn generic_param_list(&self) -> Option<GenericParamList> {
        child(&self.0)
    }
    pub fn variant_list(&self) -> Option<VariantList> {
        child(&self.0)
    }
}

impl VariantList {
    pub fn variants(&self) -> impl Iterator<Item = Variant> {
        children(&self.0)
    }
}

impl Variant {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn record_field_list(&self) -> Option<RecordFieldList> {
        child(&self.0)
    }
    pub fn tuple_field_list(&self) -> Option<TupleFieldList> {
        child(&self.0)
    }
}

impl Trait {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn generic_param_list(&self) -> Option<GenericParamList> {
        child(&self.0)
    }
    pub fn assoc_item_list(&self) -> Option<AssocItemList> {
        child(&self.0)
    }
}

impl Impl {
    pub fn generic_param_list(&self) -> Option<GenericParamList> {
        child(&self.0)
    }
    /// The trait in `impl Trait for Type`; `None` for an inherent impl.
    pub fn trait_ty(&self) -> Option<Type> {
        let mut types = children::<Type>(&self.0);
        let first = types.next();
        types.next().and(first)
    }
    /// The type that the impl is for.
    pub fn self_ty(&self) -> Option<Type> {
        let mut types = children::<Type>(&self.0);
        let first = types.next();
        types.next().or(first)
    }
    pub fn assoc_item_list(&self) -> Option<AssocItemList> {
        child(&self.0)
    }
}

impl TypeAlias {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

impl Const {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

impl Static {
    pub fn name(&self) -> Option<Name> {
        child(&self.0)
    }
    pub fn ty(&self) -> Option<Type> {
        child(&self.0)
    }
}

// ---- generics ----

ast_node!(GenericParamList, GENERIC_PARAM_LIST);
ast_node!(WhereClause, WHERE_CLAUSE);

impl GenericParamList {
    /// The type, lifetime, const and level parameters.
    pub fn params(&self) -> impl Iterator<Item = SyntaxNode> {
        self.0.children().filter(|n| {
            matches!(
                n.kind(),
                TYPE_PARAM | LIFETIME_PARAM | CONST_PARAM | LEVEL_PARAM
            )
        })
    }
}

// ---- names and paths ----

ast_node!(
    /// The name of a definition.
    Name,
    NAME
);
ast_node!(
    /// A name in a use.
    NameRef,
    NAME_REF
);
ast_node!(Path, PATH);
ast_node!(PathSegment, PATH_SEGMENT);

impl Name {
    /// The name's text.
    pub fn text(&self) -> String {
        self.0.text().to_string()
    }
}

impl NameRef {
    pub fn text(&self) -> String {
        self.0.text().to_string()
    }
}

impl Path {
    /// The path before the last `::`.
    pub fn qualifier(&self) -> Option<Path> {
        child(&self.0)
    }
    /// The last segment.
    pub fn segment(&self) -> Option<PathSegment> {
        child(&self.0)
    }
}

impl PathSegment {
    pub fn name_ref(&self) -> Option<NameRef> {
        child(&self.0)
    }
}

// ---- types, patterns and expressions ----

ast_any!(
    /// Any type.
    Type {
        PATH_TYPE,
        REF_TYPE,
        PTR_TYPE,
        TUPLE_TYPE,
        PAREN_TYPE,
        ARRAY_TYPE,
        SLICE_TYPE,
        DYN_TYPE,
        IMPL_TYPE,
        FN_PTR_TYPE,
        NEVER_TYPE,
        INFER_TYPE,
        MACRO_CALL
    }
);
ast_any!(
    /// Any pattern.
    Pat {
        IDENT_PAT,
        WILDCARD_PAT,
        REST_PAT,
        TUPLE_PAT,
        PAREN_PAT,
        SLICE_PAT,
        REF_PAT,
        OR_PAT,
        LITERAL_PAT,
        RANGE_PAT,
        PATH_PAT,
        TUPLE_STRUCT_PAT,
        RECORD_PAT
    }
);
ast_any!(
    /// Any expression.
    Expr {
        LITERAL,
        PATH_EXPR,
        UNDERSCORE_EXPR,
        CALL_EXPR,
        METHOD_CALL_EXPR,
        FIELD_EXPR,
        INDEX_EXPR,
        TRY_EXPR,
        AWAIT_EXPR,
        CAST_EXPR,
        REF_EXPR,
        PREFIX_EXPR,
        BIN_EXPR,
        RANGE_EXPR,
        PAREN_EXPR,
        TUPLE_EXPR,
        ARRAY_EXPR,
        CLOSURE_EXPR,
        RETURN_EXPR,
        BREAK_EXPR,
        CONTINUE_EXPR,
        LET_EXPR,
        IF_EXPR,
        MATCH_EXPR,
        WHILE_EXPR,
        LOOP_EXPR,
        FOR_EXPR,
        BLOCK_EXPR,
        DO_FINALLY_EXPR,
        RECORD_EXPR,
        MACRO_CALL
    }
);
ast_node!(ArgList, ARG_LIST);
ast_node!(
    /// `callee(args)`
    CallExpr,
    CALL_EXPR
);
ast_node!(
    /// `receiver.name::<T>(args)`
    MethodCallExpr,
    METHOD_CALL_EXPR
);
ast_node!(PathExpr, PATH_EXPR);

impl PathExpr {
    pub fn path(&self) -> Option<Path> {
        child(&self.0)
    }
}

impl ArgList {
    pub fn args(&self) -> impl Iterator<Item = Expr> {
        children(&self.0)
    }
}

impl CallExpr {
    pub fn callee(&self) -> Option<Expr> {
        child(&self.0)
    }
    pub fn arg_list(&self) -> Option<ArgList> {
        child(&self.0)
    }
}

impl MethodCallExpr {
    pub fn receiver(&self) -> Option<Expr> {
        child(&self.0)
    }
    pub fn name_ref(&self) -> Option<NameRef> {
        child(&self.0)
    }
    pub fn arg_list(&self) -> Option<ArgList> {
        child(&self.0)
    }
}
