//! Inlay hints, as in Rider: the type of `var`, lambda parameters and `new()`, and the names
//! of parameters, shown inside the code by the language server. Each kind can be turned off
//! (Settings > Features); everything is on by default. The options become the settings each
//! server expects.

use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlayOptions {
    pub enabled: bool,
    /// `var x` → `var x: int` (and TypeScript / Go / Rust variable types).
    pub types: bool,
    /// Types of lambda parameters and of returned values.
    pub lambda_types: bool,
    /// `new()` → `new Customer()`.
    pub object_creation: bool,
    /// `Send("x", true)` → `Send(text: "x", urgent: true)`.
    pub parameters: bool,
    /// No name when the argument already says it (`Send(text)`), or the method does (`SetName("x")`).
    pub hide_redundant: bool,
}

impl InlayOptions {
    pub const ALL_ON: InlayOptions = InlayOptions { enabled: true, types: true, lambda_types: true, object_creation: true, parameters: true, hide_redundant: true };

    pub fn to_bits(self) -> u8 {
        [self.enabled, self.types, self.lambda_types, self.object_creation, self.parameters, self.hide_redundant].iter().enumerate().map(|(i, on)| u8::from(*on) << i).sum()
    }

    pub fn from_bits(bits: u8) -> Self {
        let on = |i: u8| bits & (1 << i) != 0;
        InlayOptions { enabled: on(0), types: on(1), lambda_types: on(2), object_creation: on(3), parameters: on(4), hide_redundant: on(5) }
    }

    fn effective(self) -> Self {
        if self.enabled { self } else { InlayOptions { enabled: false, types: false, lambda_types: false, object_creation: false, parameters: false, hide_redundant: self.hide_redundant } }
    }

    /// Roslyn: options asked with `workspace/configuration` as `csharp|inlay_hints.<name>`
    /// (with the scope of its analysis: compiler problems of every file, for the Problems panel).
    pub fn csharp(self) -> Value {
        let o = self.effective();
        let text = |on: bool| Value::String(on.to_string());
        json!({
            "csharp|background_analysis": {
                "dotnet_compiler_diagnostics_scope": "fullSolution",
                "dotnet_analyzer_diagnostics_scope": "openFiles",
            },
            "csharp|inlay_hints": {
                "dotnet_enable_inlay_hints_for_parameters": text(o.parameters),
                "dotnet_enable_inlay_hints_for_literal_parameters": text(o.parameters),
                "dotnet_enable_inlay_hints_for_indexer_parameters": text(o.parameters),
                "dotnet_enable_inlay_hints_for_object_creation_parameters": text(o.parameters),
                "dotnet_enable_inlay_hints_for_other_parameters": text(o.parameters),
                "dotnet_suppress_inlay_hints_for_parameters_that_differ_only_by_suffix": text(o.hide_redundant),
                "dotnet_suppress_inlay_hints_for_parameters_that_match_method_intent": text(o.hide_redundant),
                "dotnet_suppress_inlay_hints_for_parameters_that_match_argument_name": text(o.hide_redundant),
                "csharp_enable_inlay_hints_for_types": text(o.types || o.lambda_types || o.object_creation),
                "csharp_enable_inlay_hints_for_implicit_variable_types": text(o.types),
                "csharp_enable_inlay_hints_for_lambda_parameter_types": text(o.lambda_types),
                "csharp_enable_inlay_hints_for_implicit_object_creation": text(o.object_creation),
                "csharp_enable_inlay_hints_for_collection_expressions": text(o.types),
            }
        })
    }

    /// typescript-language-server: `typescript.inlayHints` / `javascript.inlayHints`.
    pub fn typescript(self) -> Value {
        let o = self.effective();
        let hints = json!({
            "includeInlayParameterNameHints": if o.parameters { "all" } else { "none" },
            "includeInlayParameterNameHintsWhenArgumentMatchesName": !o.hide_redundant,
            "includeInlayFunctionParameterTypeHints": o.lambda_types,
            "includeInlayVariableTypeHints": o.types,
            "includeInlayVariableTypeHintsWhenTypeMatchesName": !o.hide_redundant,
            "includeInlayPropertyDeclarationTypeHints": o.types,
            "includeInlayFunctionLikeReturnTypeHints": o.lambda_types,
            "includeInlayEnumMemberValueHints": o.types,
        });
        json!({ "typescript": { "inlayHints": hints.clone() }, "javascript": { "inlayHints": hints } })
    }

    /// gopls: its `hints` setting.
    pub fn go(self) -> Value {
        let o = self.effective();
        json!({ "gopls": { "hints": {
            "assignVariableTypes": o.types,
            "rangeVariableTypes": o.types,
            "compositeLiteralTypes": o.object_creation,
            "compositeLiteralFields": o.parameters,
            "constantValues": o.types,
            "functionTypeParameters": o.lambda_types,
            "parameterNames": o.parameters,
        } } })
    }
}

/// Settings of two sources merged (objects key by key, the second winning).
pub fn merge(mut base: Value, extra: Value) -> Value {
    match (&mut base, extra) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in b {
                let merged = match a.remove(&key) {
                    Some(existing) => merge(existing, value),
                    None => value,
                };
                a.insert(key, merged);
            }
            base
        }
        (Value::Null, extra) => extra,
        // Nothing to add: the base stays (the settings of servers without inlay options).
        (_, Value::Null) => base,
        (_, extra) => extra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_become_server_settings() {
        assert_eq!(InlayOptions::from_bits(InlayOptions::ALL_ON.to_bits()), InlayOptions::ALL_ON);
        let csharp = InlayOptions::ALL_ON.csharp();
        assert_eq!(csharp["csharp|inlay_hints"]["csharp_enable_inlay_hints_for_implicit_variable_types"], "true");
        let off = InlayOptions { enabled: false, ..InlayOptions::ALL_ON };
        assert_eq!(off.csharp()["csharp|inlay_hints"]["dotnet_enable_inlay_hints_for_parameters"], "false");
        assert_eq!(InlayOptions::ALL_ON.typescript()["typescript"]["inlayHints"]["includeInlayParameterNameHints"], "all");
        assert_eq!(InlayOptions::ALL_ON.go()["gopls"]["hints"]["assignVariableTypes"], true);
        let merged = merge(json!({ "python": { "a": 1 }, "x": 1 }), json!({ "python": { "b": 2 } }));
        assert_eq!(merged, json!({ "python": { "a": 1, "b": 2 }, "x": 1 }));
        assert_eq!(merge(json!({ "css": { "validate": true } }), Value::Null), json!({ "css": { "validate": true } }), "servers without inlay options keep their settings");
    }
}
