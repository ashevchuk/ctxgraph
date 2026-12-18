//! Built-in languages: grammar, file extensions and tags query.
//!
//! Each query is the grammar's own tags query followed by ctxgraph's
//! additions in `queries/<language>.scm`.

use crate::extract::QueryExtractor;
use ctxgraph_core::Result;

/// Names of the languages compiled into this build.
pub const BUILTIN_LANGUAGES: &[&str] = &[
    #[cfg(feature = "lang-c")]
    "c",
    #[cfg(feature = "lang-cpp")]
    "cpp",
    #[cfg(feature = "lang-python")]
    "python",
    #[cfg(feature = "lang-typescript")]
    "typescript",
    #[cfg(feature = "lang-typescript")]
    "tsx",
    #[cfg(feature = "lang-javascript")]
    "javascript",
    #[cfg(feature = "lang-rust")]
    "rust",
];

/// C and C++ capture function definitions on their declarator; the
/// definition spans the whole function so its body is inside it.
#[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
const C_FAMILY_EXPAND: &[&str] = &["function_definition"];

/// Where C and C++ variables are seen: blocks, function and lambda bodies
/// with their parameters, loops with what they declare.
#[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
const C_FAMILY_SCOPES: &[&str] = &[
    "compound_statement",
    "function_definition",
    "lambda_expression",
    "for_statement",
    "for_range_loop",
];

/// Where JavaScript and TypeScript variables are seen (`var` reaches the
/// whole function; its block is the nearer, smaller choice).
#[cfg(any(feature = "lang-javascript", feature = "lang-typescript"))]
const JS_SCOPES: &[&str] = &[
    "statement_block",
    "function_declaration",
    "function_expression",
    "generator_function_declaration",
    "arrow_function",
    "method_definition",
    "for_statement",
    "for_in_statement",
];

#[cfg(feature = "lang-typescript")]
fn typescript_spec(tsx: bool) -> crate::extract::LanguageSpec {
    let (name, extensions, language): (_, &[_], _) = if tsx {
        ("tsx", &["tsx"], tree_sitter_typescript::LANGUAGE_TSX)
    } else {
        (
            "typescript",
            &["ts", "mts", "cts"],
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        )
    };
    crate::extract::LanguageSpec {
        name,
        extensions,
        language: language.into(),
        separator: ".",
        expand_to: &[],
        recognizes: None,
        member_access: &["member_expression"],
        member_receiver: ctxgraph_core::graph::Receiver::ValueOrModule,
        bare_receiver: ctxgraph_core::graph::Receiver::Name,
        imports: crate::extract::Imports::Script,
        prepare: None,
        variable_scopes: JS_SCOPES,
    }
}

/// The default query and language for `name`, if built in.
#[allow(clippy::too_many_lines)] // One entry per language.
pub fn builtin_spec(name: &str) -> Option<(crate::extract::LanguageSpec, String)> {
    #[allow(unused_imports)]
    use crate::extract::LanguageSpec;
    #[allow(unused_variables)]
    let query = |parts: &[&str]| parts.join("\n");
    match name {
        #[cfg(feature = "lang-c")]
        "c" => Some((
            LanguageSpec {
                name: "c",
                extensions: &["c", "h"],
                language: tree_sitter_c::LANGUAGE.into(),
                separator: "::",
                expand_to: C_FAMILY_EXPAND,
                recognizes: None,
                member_access: &["field_expression"],
                member_receiver: ctxgraph_core::graph::Receiver::Value,
                // A `.h` file read as C may be C++.
                bare_receiver: ctxgraph_core::graph::Receiver::NameOrMember,
                imports: crate::extract::Imports::Include,
                prepare: Some(|source| crate::macros::hide(source, false)),
                variable_scopes: C_FAMILY_SCOPES,
            },
            query(&[tree_sitter_c::TAGS_QUERY, include_str!("../queries/c.scm")]),
        )),
        #[cfg(feature = "lang-cpp")]
        "cpp" => Some((
            LanguageSpec {
                name: "cpp",
                extensions: &["cc", "cpp", "cxx", "c++", "hh", "hpp", "hxx", "h++", "h"],
                language: tree_sitter_cpp::LANGUAGE.into(),
                separator: "::",
                expand_to: C_FAMILY_EXPAND,
                recognizes: Some(crate::header::is_cpp),
                member_access: &["field_expression"],
                member_receiver: ctxgraph_core::graph::Receiver::Value,
                bare_receiver: ctxgraph_core::graph::Receiver::NameOrMember,
                imports: crate::extract::Imports::Include,
                prepare: Some(|source| crate::macros::hide(source, true)),
                variable_scopes: C_FAMILY_SCOPES,
            },
            query(&[
                tree_sitter_cpp::TAGS_QUERY,
                include_str!("../queries/cpp.scm"),
            ]),
        )),
        #[cfg(feature = "lang-python")]
        "python" => Some((
            LanguageSpec {
                name: "python",
                extensions: &["py", "pyi"],
                language: tree_sitter_python::LANGUAGE.into(),
                separator: ".",
                expand_to: &[],
                recognizes: None,
                member_access: &["attribute"],
                member_receiver: ctxgraph_core::graph::Receiver::ValueOrModule,
                bare_receiver: ctxgraph_core::graph::Receiver::Name,
                imports: crate::extract::Imports::Dotted,
                prepare: None,
                variable_scopes: &["function_definition", "lambda"],
            },
            query(&[
                tree_sitter_python::TAGS_QUERY,
                include_str!("../queries/python.scm"),
            ]),
        )),
        #[cfg(feature = "lang-typescript")]
        "typescript" | "tsx" => Some((
            typescript_spec(name == "tsx"),
            query(&[
                tree_sitter_javascript::TAGS_QUERY,
                tree_sitter_typescript::TAGS_QUERY,
                include_str!("../queries/typescript.scm"),
            ]),
        )),
        #[cfg(feature = "lang-javascript")]
        "javascript" => Some((
            LanguageSpec {
                name: "javascript",
                extensions: &["js", "mjs", "cjs", "jsx"],
                language: tree_sitter_javascript::LANGUAGE.into(),
                separator: ".",
                expand_to: &[],
                recognizes: None,
                member_access: &["member_expression"],
                member_receiver: ctxgraph_core::graph::Receiver::ValueOrModule,
                bare_receiver: ctxgraph_core::graph::Receiver::Name,
                imports: crate::extract::Imports::Script,
                prepare: None,
                variable_scopes: JS_SCOPES,
            },
            query(&[
                tree_sitter_javascript::TAGS_QUERY,
                include_str!("../queries/javascript.scm"),
            ]),
        )),
        #[cfg(feature = "lang-rust")]
        "rust" => Some((
            LanguageSpec {
                name: "rust",
                extensions: &["rs"],
                language: tree_sitter_rust::LANGUAGE.into(),
                separator: "::",
                expand_to: &[],
                recognizes: None,
                member_access: &["field_expression"],
                member_receiver: ctxgraph_core::graph::Receiver::Value,
                bare_receiver: ctxgraph_core::graph::Receiver::Name,
                imports: crate::extract::Imports::Names,
                prepare: None,
                variable_scopes: &["block", "function_item", "closure_expression"],
            },
            query(&[
                tree_sitter_rust::TAGS_QUERY,
                include_str!("../queries/rust.scm"),
            ]),
        )),
        _ => None,
    }
}

/// The built-in extractor for `name`, or `None` if the language is not in
/// this build.
pub fn builtin(name: &str) -> Option<Result<QueryExtractor>> {
    builtin_spec(name).map(|(spec, query)| QueryExtractor::new(spec, &query))
}
