//! Token and node kinds, and the `rowan` language binding.

macro_rules! syntax_kinds {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {
        /// The kind of a token or a node in the syntax tree.
        ///
        /// Token kinds come first, then node kinds. `EOF` and `__LAST` are never
        /// part of a tree.
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(u16)]
        pub enum SyntaxKind {
            $($(#[$doc])* $name),*
        }

        impl SyntaxKind {
            /// Every kind, in declaration order (the index is the raw `rowan` kind).
            pub const ALL: &'static [SyntaxKind] = &[$(SyntaxKind::$name),*];
        }
    };
}

syntax_kinds! {
    // ---- trivia ----
    WHITESPACE,
    /// `// ...`
    LINE_COMMENT,
    /// `/// ...` and `//! ...`
    DOC_COMMENT,
    /// `/* ... */`, possibly nested; an unclosed one runs to the end of the text.
    BLOCK_COMMENT,

    // ---- literals and names ----
    IDENT,
    LIFETIME,
    NUMBER,
    /// A string literal, including `b".."`, `c".."` and raw strings.
    STRING,
    /// A character or byte literal.
    CHAR,
    /// Text the lexer could not read (stray characters, an unclosed quote).
    ERROR_TOKEN,

    // ---- keywords ----
    UNDERSCORE,
    SELF_TYPE_KW,
    AS_KW,
    ASYNC_KW,
    AWAIT_KW,
    BREAK_KW,
    CONST_KW,
    CONTINUE_KW,
    CRATE_KW,
    DO_KW,
    DYN_KW,
    ELSE_KW,
    ENSURES_KW,
    ENUM_KW,
    EXTERN_KW,
    FALSE_KW,
    FINAL_KW,
    FN_KW,
    FOR_KW,
    GHOST_KW,
    IF_KW,
    IMPL_KW,
    IN_KW,
    LET_KW,
    LOOP_KW,
    MATCH_KW,
    MOD_KW,
    MOVE_KW,
    MUT_KW,
    PUB_KW,
    REF_KW,
    REQUIRES_KW,
    RETURN_KW,
    SELF_KW,
    STATIC_KW,
    STRUCT_KW,
    SUPER_KW,
    TRAIT_KW,
    TRUE_KW,
    TYPE_KW,
    UNSAFE_KW,
    USE_KW,
    WHERE_KW,
    WHILE_KW,
    /// `abstract`, `become`, `box`, `gen`, `macro`, `override`, `priv`, `try`,
    /// `typeof`, `unsized`, `virtual`, `yield`.
    RESERVED_KW,

    // ---- punctuation ----
    SHL_EQ,
    SHR_EQ,
    DOT_DOT_EQ,
    SHL,
    SHR,
    LE,
    GE,
    EQ_EQ,
    NE,
    AMP_AMP,
    PIPE_PIPE,
    COLON_COLON,
    ARROW,
    FAT_ARROW,
    DOT_DOT,
    PLUS_EQ,
    MINUS_EQ,
    STAR_EQ,
    SLASH_EQ,
    PERCENT_EQ,
    AMP_EQ,
    PIPE_EQ,
    CARET_EQ,
    PLUS,
    MINUS,
    STAR,
    SLASH,
    PERCENT,
    AMP,
    PIPE,
    CARET,
    LT,
    GT,
    EQ,
    BANG,
    L_PAREN,
    R_PAREN,
    L_BRACK,
    R_BRACK,
    L_CURLY,
    R_CURLY,
    COMMA,
    COLON,
    SEMI,
    DOT,
    QUESTION,
    POUND,
    AT,

    // ---- nodes ----
    /// Wraps skipped or unexpected input.
    ERROR,
    SOURCE_FILE,

    // items
    MODULE,
    USE,
    USE_TREE,
    USE_TREE_LIST,
    RENAME,
    FN,
    STRUCT,
    ENUM,
    TRAIT,
    IMPL,
    TYPE_ALIAS,
    CONST,
    STATIC,
    EXTERN_CRATE,
    EXTERN_BLOCK,
    /// `macro_rules! name { .. }`
    MACRO_RULES,
    /// `ghost name: { .. } = { .. };`
    GHOST_ITEM,
    /// `ghost { .. };`
    GHOST_USE,
    ATTR,
    VISIBILITY,
    ABI,
    /// `{ items }` of a module.
    ITEM_LIST,
    /// `{ items }` of an impl, trait or extern block.
    ASSOC_ITEM_LIST,

    // fields and variants
    RECORD_FIELD_LIST,
    RECORD_FIELD,
    TUPLE_FIELD_LIST,
    TUPLE_FIELD,
    GHOST_FIELD,
    VARIANT_LIST,
    VARIANT,

    // generics
    GENERIC_PARAM_LIST,
    TYPE_PARAM,
    LIFETIME_PARAM,
    CONST_PARAM,
    LEVEL_PARAM,
    WHERE_CLAUSE,
    WHERE_PRED,
    LOGIC_PRED,
    LEVEL_BOUND,
    TYPE_BOUND_LIST,
    TYPE_BOUND,
    USE_BOUND,
    FOR_BINDER,

    // functions
    PARAM_LIST,
    PARAM,
    SELF_PARAM,
    RET_TYPE,
    /// `requires { .. }`, `ensures name { .. }`, `ghost x: { .. }`, ...
    CONTRACT_CLAUSE,
    /// The `{ .. }` of a contract clause, `ghost` item or `prove!`: AnTT text.
    CONTRACT_BODY,

    // names and paths
    NAME,
    NAME_REF,
    PATH,
    PATH_SEGMENT,
    GENERIC_ARG_LIST,
    TYPE_ARG,
    LIFETIME_ARG,
    CONST_ARG,
    ASSOC_TYPE_ARG,
    ASSOC_BOUND_ARG,
    /// `(A, B) -> C` of `Fn(A, B) -> C`.
    PAREN_ARG_LIST,

    // types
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
    FN_PTR_PARAM,
    NEVER_TYPE,
    INFER_TYPE,

    // patterns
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
    RECORD_PAT,
    RECORD_PAT_FIELD_LIST,
    RECORD_PAT_FIELD,

    // expressions
    LITERAL,
    PATH_EXPR,
    UNDERSCORE_EXPR,
    CALL_EXPR,
    ARG_LIST,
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
    MATCH_ARM_LIST,
    MATCH_ARM,
    MATCH_GUARD,
    WHILE_EXPR,
    LOOP_EXPR,
    FOR_EXPR,
    /// `{ stmts }`, also `unsafe { }`, `const { }`, `async [move] { }` and labelled blocks.
    BLOCK_EXPR,
    DO_FINALLY_EXPR,
    LABEL,
    RECORD_EXPR,
    RECORD_EXPR_FIELD_LIST,
    RECORD_EXPR_FIELD,
    /// A call of a macro in item, statement, expression, pattern or type position.
    MACRO_CALL,
    /// A balanced `( .. )`, `[ .. ]` or `{ .. }`.
    TOKEN_TREE,

    // statements
    LET_STMT,
    LET_ELSE,
    EXPR_STMT,

    /// Not a kind: the end of the input.
    EOF,
    #[doc(hidden)]
    __LAST,
}

impl SyntaxKind {
    /// Whitespace and comments.
    pub fn is_trivia(self) -> bool {
        matches!(
            self,
            SyntaxKind::WHITESPACE
                | SyntaxKind::LINE_COMMENT
                | SyntaxKind::DOC_COMMENT
                | SyntaxKind::BLOCK_COMMENT
        )
    }

    /// Reserved words, including `ghost`, `requires` and `ensures`.
    pub fn is_keyword(self) -> bool {
        (SyntaxKind::UNDERSCORE as u16..=SyntaxKind::RESERVED_KW as u16).contains(&(self as u16))
    }

    /// Whether this kind is a token (as opposed to a node).
    pub fn is_token(self) -> bool {
        (self as u16) < SyntaxKind::ERROR as u16
    }
}

impl From<SyntaxKind> for rowan::SyntaxKind {
    fn from(kind: SyntaxKind) -> Self {
        rowan::SyntaxKind(kind as u16)
    }
}

/// The `rowan` language marker for Rattle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RattleLanguage {}

impl rowan::Language for RattleLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> SyntaxKind {
        SyntaxKind::ALL
            .get(raw.0 as usize)
            .copied()
            .unwrap_or(SyntaxKind::ERROR)
    }

    fn kind_to_raw(kind: SyntaxKind) -> rowan::SyntaxKind {
        kind.into()
    }
}

/// A node of the syntax tree.
pub type SyntaxNode = rowan::SyntaxNode<RattleLanguage>;
/// A token of the syntax tree.
pub type SyntaxToken = rowan::SyntaxToken<RattleLanguage>;
/// A node or a token.
pub type SyntaxElement = rowan::SyntaxElement<RattleLanguage>;
