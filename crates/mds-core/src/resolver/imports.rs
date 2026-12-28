//! Definition and import walks, with export collection.

use super::{
    attach_frontmatter_import, attach_import_span, collect_block, collect_define,
    count_module_defines, import_entry_spans, line_len_at, validate_import_path, Arc,
    CollectedDefs, ExportDirective, FrontmatterImport, FunctionDef, HashMap, HashSet,
    ImportDirective, ImportForm, ImportSite, ImportTarget, MdsError, ModuleCache, ModuleCtx,
    ModuleRef, NameKind, NameOrigin, Node, ResolvedModule, Scope,
};

/// Tell if `new` is another function than `old`, which has the same name. Two imports can
/// give the same function: directly, or in the copy that a child of its base gives.
#[inline(never)]
fn replaces(old: Option<&Arc<FunctionDef>>, new: &FunctionDef) -> bool {
    old.is_some_and(|old| match (&old.origin, &new.origin) {
        (Some(old), Some(new)) => old.file != new.file,
        _ => false,
    })
}

#[inline(never)]
fn import_function(name: &str, function: Arc<FunctionDef>, scope: &mut Scope, ctx: &ModuleCtx<'_>) {
    let replaces = replaces(scope.get_function(name), &function);
    ctx.give(name, NameKind::Function, replaces);
    scope.set_function(name, function);
}

impl ModuleCache {
    /// Resolve an import relative to an explicit directory `base_dir`.
    ///
    /// Validates the import path, resolves it via `FileSystem::normalize_in_dir`
    /// (directory-anchored — no sentinel-path coupling), then delegates to
    /// [`ModuleCache::resolve_target`], which names the input by `relative` as written.
    fn resolve_import_from(
        &mut self,
        ctx: &ModuleCtx<'_>,
        relative: &str,
        form: ImportForm,
        import_site: Option<ImportSite<'_>>,
        warnings: &mut Vec<String>,
    ) -> Result<ImportTarget, MdsError> {
        validate_import_path(relative)?;
        let key = self.normalize_module_edge(ctx, relative)?;
        let module = ModuleRef {
            key: &key,
            typed: relative,
        };
        self.resolve_target(module, ctx.runtime_vars, form, import_site, warnings)
    }

    fn resolve_module_import_from(
        &mut self,
        ctx: &ModuleCtx<'_>,
        relative: &str,
        import_site: Option<ImportSite<'_>>,
        warnings: &mut Vec<String>,
    ) -> Result<Arc<ResolvedModule>, MdsError> {
        self.resolve_import_from(ctx, relative, ImportForm::Module, import_site, warnings)?
            .into_module()
    }

    /// Bind an exported prompt, or declare its type unknown if output is pending.
    #[inline(never)]
    fn import_prompt(
        &self,
        resolved: &ResolvedModule,
        scope: &mut Scope,
        ctx: &ModuleCtx<'_>,
    ) -> bool {
        if let Some(text) = resolved.exported_prompt() {
            let prompt = text.shared_value();
            let same = scope
                .get_var("prompt")
                .is_some_and(|old| std::ptr::eq(old, &*prompt));
            ctx.give("prompt", NameKind::Prompt, !same);
            use crate::scope::{BindingOrigin, PromptBinding};
            let origin = BindingOrigin::ImportedPrompt {
                data: resolved.data,
                kind: if text.has_code {
                    PromptBinding::Code
                } else {
                    PromptBinding::Markdown
                },
            };
            scope.set_var_shared("prompt", prompt, origin);
            true
        } else if self.data.pending && resolved.is_exported("prompt") {
            // It is not known if this file has text, so it is not known to replace a prompt.
            ctx.give("prompt", NameKind::Prompt, false);
            scope.mark_pending_prompt();
            true
        } else {
            false
        }
    }

    /// Walk the AST body and collect `@define` functions (with closure capture),
    /// process `@import` directives, and record `@export` / `@export...from` entries.
    ///
    /// Returns a `CollectedDefs` struct with self-documenting field names.
    pub(super) fn collect_definitions_and_imports(
        &mut self,
        body: &[Node],
        scope: &mut Scope,
        ctx: &ModuleCtx<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<CollectedDefs, MdsError> {
        let mut defs = CollectedDefs {
            functions: HashMap::new(),
            has_explicit_exports: false,
            explicit_exports: HashSet::new(),
            block_names: HashSet::new(),
        };

        let mut block_count: usize = 0;
        let mut define_count: usize = 0;
        for node in body {
            count_module_defines(node, &mut define_count)?;
            match node {
                Node::Define(def) => collect_define(def, &mut defs, scope, ctx, self)?,
                Node::Import(import) => self.resolve_import(import, scope, ctx, warnings)?,
                Node::Export(export) => self.collect_export(export, &mut defs, ctx, warnings)?,
                Node::Block(block) => {
                    block_count += 1;
                    collect_block(block, &mut defs, block_count, ctx)?;
                }
                _ => {}
            }
        }

        Ok(defs)
    }

    /// Process a single `@export` directive, updating `defs` in place.
    ///
    /// Handles the three export forms: named (`@export foo`), re-export
    /// (`@export foo from "./bar"`), and wildcard (`@export * from "./bar"`).
    fn collect_export(
        &mut self,
        export: &ExportDirective,
        defs: &mut CollectedDefs,
        ctx: &ModuleCtx<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<(), MdsError> {
        defs.has_explicit_exports = true;
        match export {
            ExportDirective::Named { name, .. } => {
                defs.explicit_exports.insert(name.clone());
            }
            ExportDirective::ReExport {
                name,
                path: import_path,
                offset,
            } => {
                // Resolve the source module and bring in the function for
                // re-export only. Per spec: "@export from does not bring the
                // symbol into the current file's scope".
                // Note: resolve_import_from calls validate_import_path internally,
                // so path validation errors surface with correct messages automatically.
                let source_module = self
                    .resolve_module_import_from(
                        ctx,
                        import_path,
                        Some(ctx.import_site(*offset)),
                        warnings,
                    )
                    .map_err(|e| attach_import_span(e, ctx.file_str, ctx.source, *offset))?;
                let func = source_module.get_export(name).ok_or_else(|| {
                    ctx.export_error(
                        format!("cannot re-export '{name}': not exported from \"{import_path}\""),
                        *offset,
                    )
                })?;
                ctx.enter(NameOrigin::ReExport, import_path, *offset);
                // A definition that the module does not export is only for the module.
                let replaces = defs.explicit_exports.contains(name)
                    && replaces(defs.functions.get(name), &func);
                ctx.give(name, NameKind::Export, replaces);
                defs.functions.insert(name.clone(), func);
                defs.explicit_exports.insert(name.clone());
            }
            ExportDirective::Wildcard {
                path: import_path,
                offset,
            } => {
                // Re-export all exports from the target module. These are
                // available to importers but NOT in the current file's scope.
                // Note: resolve_import_from calls validate_import_path internally,
                // so path validation errors surface with correct messages automatically.
                let source_module = self
                    .resolve_module_import_from(
                        ctx,
                        import_path,
                        Some(ctx.import_site(*offset)),
                        warnings,
                    )
                    .map_err(|e| attach_import_span(e, ctx.file_str, ctx.source, *offset))?;
                let line_len = line_len_at(ctx.source, *offset);
                ctx.enter(NameOrigin::Wildcard, import_path, *offset);
                for (name, func) in source_module.get_all_exports() {
                    if defs.functions.contains_key(&name) {
                        return Err(MdsError::name_collision_at(
                            &name,
                            ctx.file_str,
                            ctx.source,
                            *offset,
                            line_len,
                        ));
                    }
                    ctx.give(&name, NameKind::Export, false);
                    defs.functions.insert(name.clone(), func);
                    defs.explicit_exports.insert(name);
                }
            }
        }
        Ok(())
    }

    fn resolve_alias_import(
        &mut self,
        path: &str,
        alias: &str,
        offset: usize,
        scope: &mut Scope,
        ctx: &ModuleCtx<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<(), MdsError> {
        crate::ask::check_binding(alias)?;
        let collision =
            || MdsError::name_collision_at(alias, ctx.file_str, ctx.source, offset, alias.len());
        if scope.get_namespace(alias).is_some() || scope.is_page_alias(alias) {
            return Err(collision());
        }
        let target = self
            .resolve_import_from(
                ctx,
                path,
                ImportForm::BodyAlias,
                Some(ctx.import_site(offset)),
                warnings,
            )
            .map_err(|e| attach_import_span(e, ctx.file_str, ctx.source, offset))?;
        match target {
            ImportTarget::Module(resolved) => {
                scope.set_namespace(alias, resolved.shared_namespace())
            }
            ImportTarget::Page(value) => {
                if crate::data::decl::RESERVED_NAMES.contains(&alias)
                    || scope.get_slot(alias).is_some()
                    || scope.get_function(alias).is_some()
                {
                    return Err(collision());
                }
                scope.set_page_alias(alias, value);
            }
        }
        Ok(())
    }

    /// Resolve all frontmatter imports, populating `scope` in the same order
    /// as the declarations. Frontmatter imports run before body imports.
    pub(super) fn resolve_frontmatter_imports(
        &mut self,
        imports: &[FrontmatterImport],
        scope: &mut Scope,
        ctx: &ModuleCtx<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<(), MdsError> {
        let spans = import_entry_spans(ctx.source, imports);
        for (i, imp) in imports.iter().enumerate() {
            let place = spans.get(i).map_or(0, |&(offset, _)| offset);
            let locate = |err| attach_frontmatter_import(err, ctx.file_str, ctx.source, &spans, i);
            match imp {
                FrontmatterImport::Alias { path, alias } => {
                    if scope.get_namespace(alias).is_some() {
                        return Err(locate(MdsError::name_collision(alias.to_string())));
                    }
                    let resolved = self
                        .resolve_module_import_from(ctx, path, None, warnings)
                        .map_err(locate)?;
                    scope.set_namespace(alias, resolved.shared_namespace());
                }
                FrontmatterImport::Merge { path } => {
                    let resolved = self
                        .resolve_module_import_from(ctx, path, None, warnings)
                        .map_err(locate)?;
                    ctx.enter(NameOrigin::Merge, path, place);
                    for (name, func) in resolved.get_all_exports() {
                        if scope.get_function(&name).is_some() {
                            return Err(locate(MdsError::name_collision(name)));
                        }
                        ctx.give(&name, NameKind::Function, false);
                        scope.set_function(&name, func);
                    }
                    self.import_prompt(&resolved, scope, ctx);
                }
                FrontmatterImport::Selective { path, names } => {
                    let resolved = self
                        .resolve_module_import_from(ctx, path, None, warnings)
                        .map_err(locate)?;
                    let not_exported = |name: &str| {
                        locate(MdsError::import_error(format!(
                            "'{name}' is not exported from '{path}' (in frontmatter imports[{i}])"
                        )))
                    };
                    ctx.enter(NameOrigin::Selective, path, place);
                    for name in names {
                        if name == "prompt" {
                            if !self.import_prompt(&resolved, scope, ctx) {
                                return Err(not_exported(name));
                            }
                        } else {
                            let function = resolved
                                .get_export(name)
                                .ok_or_else(|| not_exported(name))?;
                            import_function(name, function, scope, ctx);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn resolve_merge_import(
        &mut self,
        path: &str,
        offset: usize,
        scope: &mut Scope,
        ctx: &ModuleCtx<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<(), MdsError> {
        let resolved = self
            .resolve_module_import_from(ctx, path, Some(ctx.import_site(offset)), warnings)
            .map_err(|e| attach_import_span(e, ctx.file_str, ctx.source, offset))?;
        // Per spec: only functions and the prompt body are imported via merge.
        // Frontmatter variables from the imported module are NOT brought into scope.
        let line_len = line_len_at(ctx.source, offset);
        ctx.enter(NameOrigin::Merge, path, offset);
        for (name, func) in resolved.get_all_exports() {
            if scope.get_function(&name).is_some() || scope.is_page_alias(&name) {
                return Err(MdsError::name_collision_at(
                    &name,
                    ctx.file_str,
                    ctx.source,
                    offset,
                    line_len,
                ));
            }
            ctx.give(&name, NameKind::Function, false);
            scope.set_function(&name, func);
        }
        self.import_prompt(&resolved, scope, ctx);
        Ok(())
    }

    fn resolve_selective_import(
        &mut self,
        names: &[String],
        path: &str,
        offset: usize,
        scope: &mut Scope,
        ctx: &ModuleCtx<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<(), MdsError> {
        let resolved = self
            .resolve_module_import_from(ctx, path, Some(ctx.import_site(offset)), warnings)
            .map_err(|e| attach_import_span(e, ctx.file_str, ctx.source, offset))?;
        let line_len = line_len_at(ctx.source, offset);
        let not_exported = |name: &str| {
            MdsError::import_error_at(
                format!("'{name}' is not exported from '{path}'"),
                ctx.file_str,
                ctx.source,
                offset,
                line_len,
            )
        };
        ctx.enter(NameOrigin::Selective, path, offset);
        for name in names {
            if name == "prompt" {
                if !self.import_prompt(&resolved, scope, ctx) {
                    return Err(not_exported(name));
                }
            } else {
                let function = resolved
                    .get_export(name)
                    .ok_or_else(|| not_exported(name))?;
                if scope.is_page_alias(name) {
                    return Err(MdsError::name_collision_at(
                        name,
                        ctx.file_str,
                        ctx.source,
                        offset,
                        line_len,
                    ));
                }
                import_function(name, function, scope, ctx);
            }
        }
        Ok(())
    }

    fn resolve_import(
        &mut self,
        import: &ImportDirective,
        scope: &mut Scope,
        ctx: &ModuleCtx<'_>,
        warnings: &mut Vec<String>,
    ) -> Result<(), MdsError> {
        match import {
            ImportDirective::Alias {
                path,
                alias,
                offset,
            } => self.resolve_alias_import(path, alias, *offset, scope, ctx, warnings),
            ImportDirective::Merge { path, offset } => {
                self.resolve_merge_import(path, *offset, scope, ctx, warnings)
            }
            ImportDirective::Selective {
                names,
                path,
                offset,
                ..
            } => self.resolve_selective_import(names, path, *offset, scope, ctx, warnings),
        }
    }
}
