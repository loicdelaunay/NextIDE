//! UI-independent core of NextIDE: storage, project model, SDK management, builds,
//! code index, syntax highlighting and the language-server client.

pub mod ai;
pub mod audit;
pub mod bookmarks;
pub mod buffer;
pub mod carets;
pub mod build;
pub mod chat;
pub mod cleanup;
pub mod codevision;
pub mod completion;
pub mod coverage;
pub mod toollayout;
pub mod codescan;
pub mod dap;
pub mod breakpoints;
pub mod debugadapter;
pub mod processes;
pub mod hotreload;
pub mod db;
pub mod dbserver;
pub mod decompiler;
pub mod docs;
pub mod doccomment;
pub mod docker;
pub mod dotnettool;
pub mod dotnetdocs;
pub mod editorconfig;
pub mod engines;
pub mod efcore;
pub mod endpoints;
pub mod folding;
pub mod fonts;
pub mod fsharp;
pub mod generate;
pub mod gitbridge;
pub mod gpu;
pub mod curl;
pub mod hierarchy;
pub mod httpfile;
pub mod httphistory;
pub mod httprun;
pub mod httpscript;
pub mod index;
pub mod inspections;
pub mod inlay;
pub mod keywords;
pub mod langs;
pub mod livetemplates;
pub mod lsp;
pub mod media;
pub mod mobile;
pub mod navhistory;
pub mod net;
pub mod nuget;
pub mod openapi;
pub mod occurrences;
pub mod paths;
pub mod preview;
pub mod process;
pub mod profiler;
pub mod proto;
pub mod publish;
pub mod recent;
pub mod replace;
pub mod resx;
pub mod project;
pub mod razor;
pub mod refactor;
pub mod runconfig;
pub mod sdk;
pub mod selection;
pub mod semantic;
pub mod spell;
pub mod sqlite;
pub mod syntax;
pub mod textrender;
pub mod templates;
pub mod todo;
pub mod terminal;
pub mod toolchain;
pub mod unittest;
pub mod visual_rows;
pub mod update;
pub mod xaml;
pub mod usersecrets;

/// Errors are reported to the user as text; a plain string keeps every layer simple.
pub type Res<T> = Result<T, String>;

pub(crate) fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}
