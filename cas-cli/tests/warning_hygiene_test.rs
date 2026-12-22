//! Regression checks for platform, process and test-crate build boundaries.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use syn::{Attribute, Block, Expr, Item, Meta, Stmt, UseTree, visit::Visit};

const DAEMON: &str = "crates/cas-factory-runtime/src/factory/daemon";

#[test]
fn runtime_safeguards_stay_enabled_with_test_support() {
    // Cargo enables cas-runtime's test-support feature through cas's dev-dependencies.
    assert!(!cas::in_unit_test_process());
    // The registry scan keeps the shipped 100 ms per row.
    let read = |_: &Path| std::thread::sleep(Duration::from_millis(400));
    let deadline = Instant::now() + Duration::from_secs(20);
    let rows = cas::store::known_repos::scan_registry_paths(&[PathBuf::from("/slow")], deadline, read);
    assert_eq!(rows, [None]);
}

fn module_root(root: &Path) -> PathBuf {
    if root.with_extension("rs").is_file() { root.with_extension("rs") } else { root.join("mod.rs") }
}

// Parse only candidates in the owning module, whether inline, name.rs or name/.
// Reading at test time keeps application sources out of runtime's build inputs.
fn items(module: &str, symbol: &str) -> Vec<Item> {
    let root = cas::test_paths::workspace_root().join(module);
    let mut files = vec![root.with_extension("rs")];
    if root.is_dir() {
        files.extend(walkdir::WalkDir::new(root).into_iter().map(|entry| entry.unwrap().into_path()));
    }
    let mut items = Vec::new();
    for file in files {
        if file.extension().is_some_and(|ext| ext == "rs") && file.is_file() {
            let source = std::fs::read_to_string(&file).unwrap();
            if source.contains(symbol) {
                items.extend(syn::parse_file(&source).unwrap().items);
            }
        }
    }
    let mut flat = Vec::new();
    while let Some(item) = items.pop() {
        if let Item::Mod(module) = item {
            if let Some((_, nested)) = module.content {
                items.extend(nested);
            }
        } else {
            flat.push(item);
        }
    }
    flat
}

fn cfg(attrs: &[Attribute]) -> impl Iterator<Item = Meta> {
    attrs.iter().filter(|a| a.path().is_ident("cfg")).map(|a| a.parse_args().unwrap())
}

fn setting(meta: &Meta, name: &str) -> Option<String> {
    let Meta::NameValue(pair) = meta else { return None };
    let Expr::Lit(lit) = &pair.value else { return None };
    let syn::Lit::Str(s) = &lit.lit else { return None };
    pair.path.is_ident(name).then(|| s.value())
}

fn terms(list: &syn::MetaList) -> syn::punctuated::Punctuated<Meta, syn::Token![,]> {
    list.parse_args_with(syn::punctuated::Punctuated::parse_terminated).unwrap()
}

fn linux_only(attrs: &[Attribute]) -> bool {
    fn requires_linux(m: &Meta) -> bool {
        setting(m, "target_os").as_deref() == Some("linux")
            || matches!(m, Meta::List(list) if list.path.is_ident("all") && terms(list).iter().any(requires_linux))
    }
    cfg(attrs).any(|m| requires_linux(&m))
}

// Follow declarations so a cfg applies to the entire module, including file children.
fn function_scopes(root: &Path) -> Vec<(String, bool)> {
    fn read(path: PathBuf, dir: PathBuf, inherited: bool) -> (Vec<Item>, PathBuf, PathBuf, bool) {
        let source = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        let file = syn::parse_file(&source).unwrap();
        (file.items, dir, path.parent().unwrap().to_owned(), inherited || linux_only(&file.attrs))
    }
    let mut pending = vec![read(module_root(root), root.to_owned(), false)];
    let mut found = Vec::new();
    while let Some((items, dir, path_base, linux)) = pending.pop() {
        for item in items {
            match item {
                Item::Fn(f) => found.push((f.sig.ident.to_string(), linux || linux_only(&f.attrs))),
                Item::Mod(m) => {
                    let gated = linux || linux_only(&m.attrs);
                    let child = dir.join(m.ident.to_string());
                    if let Some((_, items)) = m.content {
                        pending.push((items, child.clone(), child, gated));
                    } else if let Some(path) = m.attrs.iter().find_map(|a| setting(&a.meta, "path")) {
                        // #[path] is relative to the declaring file, even in name.rs.
                        let path = path_base.join(path);
                        let parent = path.parent().unwrap().to_owned();
                        pending.push(read(path, parent, gated));
                    } else {
                        pending.push(read(module_root(&child), child, gated));
                    }
                }
                _ => {}
            }
        }
    }
    found
}

#[test]
fn linux_cfg_follows_inline_and_file_modules_without_leaking_to_peers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("mod.rs"), r#"
        #[cfg(target_os = "linux")] mod inline { fn inside() {} }
        #[cfg(all(test, target_os = "linux"))] mod child;
        mod sibling { fn peer() {} }
    "#).unwrap();
    std::fs::write(root.join("child.rs"), "fn external() {}").unwrap();
    let functions = function_scopes(root);
    for (name, linux) in [("inside", true), ("external", true), ("peer", false)] {
        assert!(functions.contains(&(name.to_owned(), linux)), "{name}");
    }
}

fn test_support(meta: Meta) -> bool {
    let Meta::List(list) = meta else { return false };
    if !list.path.is_ident("any") {
        return false;
    }
    let terms = terms(&list);
    terms.len() == 2
        && terms.iter().any(|m| m.path().is_ident("test"))
        && terms.iter().any(|m| setting(m, "feature").as_deref() == Some("test-support"))
}

fn exports(tree: &UseTree, name: &str) -> bool {
    match tree {
        UseTree::Name(item) => item.ident == name,
        UseTree::Path(path) => exports(&path.tree, name),
        UseTree::Group(group) => group.items.iter().any(|item| exports(item, name)),
        _ => false,
    }
}

#[test]
fn warning_only_symbols_are_scoped_to_the_builds_that_use_them() {
    let workspace = cas::test_paths::workspace_root();
    let factory = function_scopes(&workspace.join("cas-cli/src/cli/factory"));
    let signals = function_scopes(&workspace.join("crates/cas-runtime/src/server_signals"));
    let daemon = function_scopes(&workspace.join("crates/cas-mcp-server/src/daemon"));
    for (functions, prefix, required) in [
        (&factory, "parse_num_threads_from_proc_stat", 5),
        (&signals, "parse_starttime_from_stat", 1),
        (&signals, "stat_state_is_dead", 1),
        (&daemon, "parse_starttime_from_stat", 2),
    ] {
        let mut found = 0;
        for (name, linux) in functions {
            if name.starts_with(prefix) {
                assert!(*linux, "{name} must be Linux-only");
                found += 1;
            }
        }
        assert!(found >= required, "missing {prefix} helpers or tests");
    }

    let factory = items("crates/cas-factory-runtime/src/factory", "intro_prompt");
    for name in ["queue_codex_worker_intro_prompt", "queue_supervisor_intro_prompt"] {
        assert!(
            factory.iter().any(|item| matches!(item, Item::Use(u)
            if matches!(u.vis, syn::Visibility::Public(_)) && matches!(&u.tree, UseTree::Path(p)
                if p.ident == "app" && exports(&p.tree, name)) && cfg(&u.attrs).any(test_support))),
            "{name} must be re-exported only for tests and test-support"
        );
    }

    // Helpers are compiled independently for each integration binary.
    let source = std::fs::read_to_string(module_root(&workspace.join("cas-cli/tests/support"))).unwrap();
    let file = syn::parse_file(&source).unwrap();
    assert!(
        file.attrs.iter().any(|attr| {
            let Meta::List(list) = &attr.meta else { return false };
            list.path.is_ident("allow")
                && terms(list).iter().any(|m| m.path().is_ident("dead_code"))
                && terms(list).iter().any(|m| m.path().is_ident("reason"))
        }),
        "shared test helpers need a documented dead_code allowance"
    );

    struct InheritedWrite;
    impl<'ast> Visit<'ast> for InheritedWrite {
        fn visit_use_rename(&mut self, import: &'ast syn::UseRename) {
            assert!(!(import.ident == "Write" && import.rename == "_"), "daemon tests inherit Write");
        }
    }
    for item in items(&format!("{DAEMON}/process"), "Write") {
        InheritedWrite.visit_item(&item);
    }
}

fn body(module: &str, owner: &str, name: &str) -> Block {
    let symbol = if owner.is_empty() { name } else { "ignore_sigpipe_for_server" };
    for item in items(module, symbol) {
        match item {
            Item::Fn(f)
                if owner.is_empty() && f.sig.ident == name && !cfg(&f.attrs).any(|m| m.path().is_ident("not")) =>
            {
                return *f.block;
            }
            Item::Impl(i) if matches!(&*i.self_ty, syn::Type::Path(ty) if ty.path.is_ident(owner)) => {
                for method in i.items {
                    if let syn::ImplItem::Fn(f) = method
                        && f.sig.ident == name
                    {
                        return f.block;
                    }
                }
            }
            _ => {}
        }
    }
    panic!("missing {module} {owner}::{name}");
}

fn named(expr: &Expr, name: &str) -> bool {
    matches!(expr, Expr::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == name))
}

fn guarded(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Expr(Expr::Call(call), _) if call.attrs.is_empty()
        && named(&call.func, "ignore_sigpipe_for_server") && call.args.is_empty())
}

fn guarded_at_startup(block: &Block, name: &str) -> bool {
    let Some(guard) = block.stmts.iter().position(guarded) else { return false };
    let before = &block.stmts[..guard];
    let after = &block.stmts[guard + 1..];
    match name {
        "serve_foreground" | "serve_execute" => before.iter().all(|s| matches!(s, Stmt::Item(_))),
        "serve" => matches!(after, [Stmt::Expr(Expr::Call(c), _)] if named(&c.func, "serve_requests")),
        // A parent can disconnect during boot progress, before daemon.run().
        "run_daemon" | "run_daemon_with_boot_progress" => !after.is_empty() && before.iter().all(|s| {
            matches!(s, Stmt::Item(_)) || matches!(s, Stmt::Expr(Expr::Try(t), _)
                if matches!(&*t.expr, Expr::Call(c) if named(&c.func, "validate_daemon_start")))
        }),
        _ => !after.is_empty(),
    }
}

#[derive(Default)]
struct Calls<'a>(Vec<&'a syn::ExprCall>);

impl<'a> Visit<'a> for Calls<'a> {
    fn visit_expr_call(&mut self, call: &'a syn::ExprCall) {
        self.0.push(call);
        syn::visit::visit_expr_call(self, call);
    }
}

#[test]
fn startup_rejects_nested_and_late_guards() {
    let missing: Block = syn::parse_quote!({
        if verbose {
            ignore_sigpipe_for_server();
        }
        serve_requests();
    });
    assert!(!guarded_at_startup(&missing, "serve_foreground"));
    let late: Block = syn::parse_quote!({
        let mut daemon = init_phase.run_with_progress()?;
        ignore_sigpipe_for_server();
        daemon.run().await
    });
    assert!(!guarded_at_startup(&late, "run_daemon_with_boot_progress"));
}

#[test]
fn every_long_lived_server_entry_point_ignores_sigpipe() {
    for (module, owner, name) in [
        ("cas-cli/src/cli/hub", "", "serve_foreground"),
        ("cas-cli/src/cli", "", "serve_execute"),
        ("cas-cli/src/bridge/server", "ServerOptions", "serve"),
        (DAEMON, "", "run_daemon"),
        (DAEMON, "", "run_daemon_with_boot_progress"),
        (DAEMON, "", "from_app_after_fork"),
        (DAEMON, "FactoryDaemon", "run"),
    ] {
        let block = body(module, owner, name);
        assert!(guarded_at_startup(&block, name), "{name} must ignore SIGPIPE at startup");
    }

    // The legacy fork entry delegates signal setup to the shared constructor.
    let after_fork = body(DAEMON, "", "run_daemon_after_fork");
    let mut calls = Calls::default();
    calls.visit_block(&after_fork);
    assert!(calls.0.iter().any(|c| named(&c.func, "from_app_after_fork")));

    for name in ["fork_into_daemon", "fork_first_daemon"] {
        let block = body(DAEMON, "", name);
        let child = block
            .stmts
            .iter()
            .find_map(|stmt| {
                let Stmt::Expr(Expr::Match(fork), _) = stmt else { return None };
                fork.arms.iter().find_map(|arm| {
                    let syn::Pat::TupleStruct(ok) = &arm.pat else { return None };
                    let Expr::Block(branch) = &*arm.body else { return None };
                    matches!(ok.elems.first(), Some(syn::Pat::Path(p)) if p.path.segments.last()?.ident == "Child")
                        .then_some(&branch.block)
                })
            })
            .unwrap_or_else(|| panic!("{name}: missing fork child"));
        assert!(
            matches!(child.stmts.as_slice(), [Stmt::Local(local), guard, ..]
            if local.init.as_ref().is_some_and(|init| matches!(&*init.expr, Expr::Call(c) if named(&c.func, "setsid")))
                && guarded(guard)),
            "{name}: install SIGPIPE guard immediately after setsid"
        );
    }
}

#[test]
fn short_lived_commands_keep_mains_sigpipe_default() {
    let main = body("cas-cli/src/main", "", "main");
    let mut calls = Calls::default();
    calls.visit_block(&main);
    assert!(!calls.0.iter().any(|c| named(&c.func, "ignore_sigpipe_for_server")));
    let dispositions: Vec<_> = calls
        .0
        .iter()
        .filter(|c| named(&c.func, "signal") && c.args.len() == 2 && named(&c.args[0], "SIGPIPE"))
        .collect();
    assert!(!dispositions.is_empty() && dispositions.iter().all(|c| named(&c.args[1], "SIG_DFL")));
}
