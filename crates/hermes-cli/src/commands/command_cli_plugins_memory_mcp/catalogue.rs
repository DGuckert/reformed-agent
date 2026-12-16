// ---------------------------------------------------------------------------
// Plugin catalogue: refresh, search, show, and install or update by name
// ---------------------------------------------------------------------------

use hermes_agent::plugin_catalogue;

const PLUGIN_CATALOGUE_MISSING: &str = "No plugin catalogue on this machine. `hermes plugins refresh` downloads it from hermes-agent.nousresearch.com on request.";

/// How `hermes plugins` reaches the catalogue: where `refresh` fetches it
/// from, and how every other action reads the cached copy, with no network.
struct PluginCatalogueAccess<'a> {
    origin: plugin_catalogue::Origin<'a>,
    cached: &'a dyn Fn() -> Result<Option<plugin_catalogue::Catalogue>, String>,
}

impl PluginCatalogueAccess<'_> {
    /// The cached catalogue; `None` when there is none.
    fn read(&self) -> Result<Option<plugin_catalogue::Catalogue>, AgentError> {
        (self.cached)().map_err(|error| {
            AgentError::Config(format!(
                "the plugin catalogue cannot be read ({error}); run `hermes plugins refresh` to fetch it again"
            ))
        })
    }
}

/// What a user reads about a removed entry.
fn plugin_catalogue_removal(removed: &plugin_catalogue::Removed) -> String {
    let date = if removed.date.is_empty() {
        String::new()
    } else {
        format!(" on {}", shown(&removed.date))
    };
    let reason = if removed.reason.is_empty() {
        "no reason given".to_string()
    } else {
        shown(&removed.reason)
    };
    format!(
        "'{}' was removed from the plugin catalogue{date}: {reason}",
        shown(&removed.name)
    )
}

/// The update lines for a move from commit `old` to `new` of `repo`, with
/// the page comparing them for a GitHub repository.
fn plugin_catalogue_pin_change(repo: &str, old: &str, new: &str) -> String {
    let compare = plugin_catalogue::compare_url(repo, old, new).map_or(String::new(), |url| {
        format!("\n    Changes: {}", shown(&url))
    });
    format!("    {} -> {}{compare}", shown(old), shown(new))
}

/// `hermes plugins refresh`: fetch the catalogue, the only time it is fetched.
async fn refresh_plugin_catalogue(access: &PluginCatalogueAccess<'_>) -> Result<(), AgentError> {
    let cache = plugin_catalogue::cache_path(&hermes_config::hermes_home());
    println!(
        "Fetching the plugin catalogue from {} ...",
        access.origin.url
    );
    let refreshed = plugin_catalogue::refresh_from(&cache, &access.origin).await?;
    let catalogue = &refreshed.catalogue;
    println!("Plugin catalogue saved to {}", cache.display());
    println!("  From:      {}", shown(&refreshed.host));
    println!("  Generated: {}", shown(&catalogue.generated_at));
    println!("  Entries:   {}", catalogue.entries.len());
    println!(
        "  Skipped:   {} (unreadable or failed checks)",
        catalogue.skipped
    );
    Ok(())
}

/// `hermes plugins search [term] [--json]` and `browse`, from the cache.
/// With no cache, `--json` prints an empty list and says why on stderr.
fn search_plugin_catalogue(
    access: &PluginCatalogueAccess<'_>,
    term: Option<&str>,
    json: bool,
) -> Result<(), AgentError> {
    let Some(catalogue) = access.read()? else {
        if json {
            eprintln!("{PLUGIN_CATALOGUE_MISSING}");
            println!("[]");
        } else {
            println!("{PLUGIN_CATALOGUE_MISSING}");
        }
        return Ok(());
    };
    let found = catalogue.search(term.unwrap_or(""));
    if json {
        let rows: Vec<serde_json::Value> = found
            .iter()
            .map(|entry| {
                let can = plugin_catalogue::runnable(entry);
                serde_json::json!({
                    "name": shown(&entry.name),
                    "tier": shown(&entry.tier),
                    "category": shown(&entry.category),
                    "ra_can_run": can.label(),
                    "reason": shown(&can.reason()),
                    "licence": entry.stated_licence().map(shown),
                    "repo": shown(&entry.repo),
                    "sha": shown(&entry.sha),
                    "subdir": entry.subdir.as_deref().map(shown),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).expect("JSON values serialise")
        );
        return Ok(());
    }
    if found.is_empty() {
        println!(
            "No catalogue entry matches '{}'.",
            shown(term.unwrap_or(""))
        );
        return Ok(());
    }
    println!("{}", plugin_catalogue_table(&found));
    println!(
        "{} of {} catalogue entries; catalogue generated {}.",
        found.len(),
        catalogue.entries.len(),
        shown(&catalogue.generated_at)
    );
    Ok(())
}

/// The search table: name, tier, category, whether Reformed Agent can run
/// it and why, and licence.
fn plugin_catalogue_table(entries: &[&plugin_catalogue::Entry]) -> String {
    let heading = ["NAME", "TIER", "CATEGORY", "RA CAN RUN", "LICENCE"].map(String::from);
    let rows: Vec<[String; 5]> = std::iter::once(heading)
        .chain(entries.iter().map(|entry| {
            let can = plugin_catalogue::runnable(entry);
            [
                shown(&entry.name),
                shown(&entry.tier),
                shown(&entry.category),
                format!("{} ({})", can.label(), shown(&can.reason())),
                shown(entry.stated_licence().unwrap_or("unstated")),
            ]
        }))
        .collect();
    let width = |column: usize| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    };
    let (name, tier, category, can) = (width(0), width(1), width(2), width(3));
    rows.iter()
        .map(|row| {
            format!(
                "{:<name$}  {:<tier$}  {:<category$}  {:<can$}  {}",
                row[0], row[1], row[2], row[3], row[4]
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `hermes plugins show <name>` for a plugin that is not installed: its
/// catalogue entry, or why it was removed. Whether there was one to show. A
/// cache that is missing or cannot be read has none, and says nothing, so
/// an unknown name reads as before.
fn show_plugin_catalogue_entry(access: &PluginCatalogueAccess<'_>, name: &str) -> bool {
    let Some(catalogue) = (access.cached)().ok().flatten() else {
        return false;
    };
    if let Some(removed) = catalogue.removed_match(name, None) {
        println!("Plugin {}", plugin_catalogue_removal(removed));
        return true;
    }
    let Some(entry) = catalogue.find(name) else {
        return false;
    };
    let text = |value: Option<&str>| shown(value.unwrap_or("-"));
    let list = |values: &[String]| {
        if values.is_empty() {
            "none".to_string()
        } else {
            values
                .iter()
                .map(|value| shown(value))
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    let caps = &entry.capabilities;
    let can = plugin_catalogue::runnable(entry);
    println!(
        "Plugin: {} (in the catalogue; not installed)",
        shown(&entry.name)
    );
    println!("Title:              {}", text(entry.title.as_deref()));
    println!("Description:        {}", shown(&entry.description));
    println!("Tier:               {}", shown(&entry.tier));
    println!("Category:           {}", shown(&entry.category));
    println!("Maintainer:         {}", shown(&entry.maintainer));
    println!("Repository:         {}", shown(&entry.repo));
    println!("Pinned commit:      {}", shown(&entry.sha));
    println!("Folder:             {}", text(entry.subdir.as_deref()));
    println!("Version:            {}", text(entry.version.as_deref()));
    println!(
        "Requires Hermes:    {}",
        text(entry.requires_hermes.as_deref())
    );
    println!("Platforms:          {}", list(&entry.platforms));
    println!("Provides tools:     {}", list(&caps.provides_tools));
    println!("Provides hooks:     {}", list(&caps.provides_hooks));
    println!("Provides middleware: {}", list(&caps.provides_middleware));
    println!("Requires env:       {}", list(&caps.requires_env));
    println!("Licence:            {}", shown(entry.licence()));
    println!(
        "RA can run:         {} ({})",
        can.label(),
        shown(&can.reason())
    );
    println!("Docs:               {}", text(entry.docs_url.as_deref()));
    true
}

/// `hermes plugins install <name>`: the cached catalogue's entry, at the
/// commit it pins. Only an Agent Plugins v1 portable package is installed,
/// disabled, as upstream installs one.
async fn install_from_plugin_catalogue(
    access: &PluginCatalogueAccess<'_>,
    plugins_dir: &Path,
    name: &str,
    git_ref: Option<&str>,
    allow_untrusted_git_host: bool,
) -> Result<(), AgentError> {
    if plugin_folder(plugins_dir, name)
        .is_some_and(|target| hermes_agent::plugin_provenance::present(&target))
    {
        println!("Plugin '{}' is already installed.", shown(name));
        return Ok(());
    }
    let Some(catalogue) = access.read()? else {
        println!("{PLUGIN_CATALOGUE_MISSING}");
        println!(
            "  Run `hermes plugins refresh`, then install '{}' again, or install from a URL or owner/repo.",
            shown(name)
        );
        return Ok(());
    };
    let refused = |removed: &plugin_catalogue::Removed| -> Result<(), AgentError> {
        println!(
            "  \u{2717} Not installed: {}",
            plugin_catalogue_removal(removed)
        );
        Ok(())
    };
    if let Some(removed) = catalogue.removed_match(name, None) {
        return refused(removed);
    }
    let Some(entry) = catalogue.find(name) else {
        println!("  Plugin '{}' is not in the plugin catalogue.", shown(name));
        println!("  Try installing from a URL or GitHub repo instead:");
        println!("    hermes plugins install https://github.com/user/repo");
        println!("    hermes plugins install gh:user/repo");
        return Ok(());
    };
    if let Some(removed) = catalogue.removed_match(&entry.name, Some(&entry.repo)) {
        return refused(removed);
    }
    if git_ref.is_some() {
        return Err(AgentError::Config(format!(
            "--ref is refused for '{}': a catalogue plugin is installed at the commit the catalogue pins ({})",
            shown(&entry.name),
            shown(&entry.sha)
        )));
    }
    let can = plugin_catalogue::runnable(entry);
    if matches!(can, plugin_catalogue::Runnable::BuiltIn(_)) {
        println!("  {}; nothing to install.", can.reason());
        return Ok(());
    }
    let target = plugins_dir.join(&entry.name);
    if hermes_agent::plugin_provenance::present(&target) {
        println!("Plugin '{}' is already installed.", shown(&entry.name));
        return Ok(());
    }
    tokio::fs::create_dir_all(plugins_dir)
        .await
        .map_err(|e| AgentError::Io(format!("Failed to create plugins dir: {}", e)))?;
    println!(
        "  Found '{}' in the plugin catalogue: {} at {}",
        shown(&entry.name),
        shown(&entry.repo),
        shown(&entry.sha)
    );
    let staged = match stage_plugin_catalogue_entry(plugins_dir, entry).await? {
        Ok(staged) => staged,
        Err(why) => {
            println!("  \u{2717} Not installed: {why}; the fetched clone was removed.");
            return Ok(());
        }
    };
    if !check_staged_plugin_security(&staged.dir, allow_untrusted_git_host) {
        return Ok(());
    }
    hermes_agent::plugin_provenance::disable(&staged.dir)
        .map_err(|e| AgentError::Io(format!("Failed to disable plugin: {}", e)))?;
    place_plugin(&staged, &target)?;
    println!(
        "  \u{2713} Plugin '{}' installed, disabled: {}",
        shown(&entry.name),
        target.display()
    );
    let env = &entry.capabilities.requires_env;
    println!("    Licence:      {}", shown(entry.licence()));
    println!(
        "    Requires env: {}",
        if env.is_empty() {
            "none declared".to_string()
        } else {
            env.iter()
                .map(|name| shown(name))
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    match hermes_agent::plugin_provenance::record_subfolder(
        &hermes_config::hermes_home(),
        &target,
        &entry.name,
        &entry.repo,
        &entry.sha,
        entry.subdir.as_deref(),
    ) {
        Ok(recorded) => print_recorded(&target, &recorded),
        Err(error) => println!("  \u{26a0} Provenance not recorded: {}", error),
    }
    println!(
        "    Review it, then run `hermes plugins enable {}`.",
        entry.name
    );
    Ok(())
}

/// Resolves `subdir` inside `root` without following any symlink at any
/// path component, and verifies the canonical directory stays inside `root`.
fn safe_staged_subdir(root: &Path, subdir: &str) -> Option<PathBuf> {
    let mut current = root.to_path_buf();
    let mut saw_component = false;
    for component in Path::new(subdir).components() {
        let std::path::Component::Normal(part) = component else {
            return None;
        };
        current.push(part);
        if !hermes_agent::plugin_provenance::plain_dir(&current) {
            return None;
        }
        saw_component = true;
    }
    if !saw_component {
        return None;
    }
    let root_canon = std::fs::canonicalize(root).ok()?;
    let target_canon = std::fs::canonicalize(&current).ok()?;
    target_canon.starts_with(&root_canon).then_some(current)
}

/// Clone `entry` at the commit it pins, refuse any other commit, narrow the
/// staged plugin to the entry's folder (moved out of the clone, so the
/// clone's `.git` stays behind) and refuse anything but a portable package.
/// The inner error says why, to print; the clone is removed with it.
async fn stage_plugin_catalogue_entry(
    plugins_dir: &Path,
    entry: &plugin_catalogue::Entry,
) -> Result<Result<StagedPlugin, String>, AgentError> {
    let source = match hermes_agent::plugin_provenance::canonical_source(&entry.repo) {
        Ok(source) => source,
        Err(why) => return Ok(Err(why)),
    };
    let mut staged = match clone_plugin(plugins_dir, &source, Some(&entry.sha)).await? {
        Ok(staged) => staged,
        Err(why) => return Ok(Err(why)),
    };
    match staged_commit(&staged.dir).await {
        Ok(commit) if commit == entry.sha => {}
        Ok(commit) => {
            return Ok(Err(format!(
                "the fetched commit {} is not the commit the catalogue pins, {}",
                shown(&commit),
                shown(&entry.sha)
            )))
        }
        Err(why) => return Ok(Err(format!("cannot read the fetched commit ({why})"))),
    }
    if let Some(subdir) = entry.subdir.as_deref() {
        let Some(package) = safe_staged_subdir(&staged.dir, subdir) else {
            return Ok(Err(format!(
                "the repository has no folder {}",
                shown(subdir)
            )));
        };
        let moved = staged.folder.path().join("package");
        tokio::fs::rename(&package, &moved)
            .await
            .map_err(|e| AgentError::Io(format!("Failed to move the plugin's folder: {e}")))?;
        staged.dir = moved;
    }
    // Only the selected folder is installed. Reject links inside it before
    // reading the manifest, even when the rest of the repository is discarded.
    let staged = match verify_staged_plugin(staged) {
        Ok(staged) => staged,
        Err(why) => return Ok(Err(why)),
    };
    Ok(match plugin_catalogue::package_format(&staged.dir) {
        plugin_catalogue::PackageFormat::Portable => Ok(staged),
        plugin_catalogue::PackageFormat::InvalidManifest(why) => {
            Err(format!("invalid Agent Plugins v1 manifest ({why})"))
        }
        plugin_catalogue::PackageFormat::NativePython => Err(plugin_catalogue::NO_PYTHON.into()),
        plugin_catalogue::PackageFormat::Other(found) => Err(format!(
            "not an Agent Plugins v1 package, as it has no plugin.json at its root; found: {}",
            if found.is_empty() {
                "nothing".to_string()
            } else {
                found
                    .iter()
                    .map(|name| shown(name))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        )),
    })
}

/// `update` for the plugin in `path` when it is a portable package, which
/// only the catalogue installs: `None` for any other plugin, which the
/// generic update handles; else whether it was updated. A portable package
/// never falls through to the generic update. It is updated only when its
/// recorded name, source and folder still match a cached entry, and then to
/// the commit that entry pins, never to the default branch.
async fn update_from_plugin_catalogue(
    catalogue: Option<&plugin_catalogue::Catalogue>,
    record: &hermes_agent::plugin_provenance::LoadedRecord,
    path: &Path,
    dir_name: &str,
    plugins_dir: &Path,
    hermes_home: &Path,
    allow_untrusted_git_host: bool,
) -> Result<Option<bool>, AgentError> {
    if !hermes_agent::plugin_provenance::plain_file(&path.join("plugin.json")) {
        return Ok(None);
    }
    println!("  Checking updates for '{}'...", shown(dir_name));
    let skip = |why: String| {
        println!("    Skipped: {why}.");
        Ok(Some(false))
    };
    let Some(catalogue) = catalogue else {
        return skip("a portable package, whose pinned commit is in the plugin catalogue; run `hermes plugins refresh` first".into());
    };
    let prior = hermes_agent::plugin_provenance::check(record, path, dir_name);
    let Some(recorded) = prior.entry.clone() else {
        return skip(prior.describe(dir_name, path));
    };
    if recorded.git_ref.is_some() {
        return skip("installed with an explicit Git ref".into());
    }
    if let Some(removed) = catalogue.removed_match(&recorded.name, Some(&recorded.source)) {
        return skip(plugin_catalogue_removal(removed));
    }
    let Some(entry) = catalogue.find(&recorded.name).filter(|entry| {
        entry.subdir == recorded.subfolder
            && hermes_agent::plugin_provenance::canonical_source(&entry.repo)
                .is_ok_and(|source| source == recorded.source)
    }) else {
        return skip("no longer in the plugin catalogue with the name, repository and folder it was installed from; it is left as it is".into());
    };
    if prior.state != hermes_agent::plugin_provenance::PluginState::Verified {
        return skip(prior.describe(&recorded.name, path));
    }
    let Some(old) = recorded.commit.as_deref() else {
        return skip("recorded from the files on disk, with no commit, so an update would replace what you reviewed; reinstall it from the catalogue to take its pinned commit".into());
    };
    if old == entry.sha {
        println!("    Up to date ({})", entry.sha);
        return Ok(Some(false));
    }
    println!(
        "{}",
        plugin_catalogue_pin_change(&entry.repo, old, &entry.sha)
    );
    let fail = |why: &str| {
        println!("    Update failed: {why}; the plugin and its record are unchanged.");
        Ok(Some(false))
    };
    let staged = match stage_plugin_catalogue_entry(plugins_dir, entry).await? {
        Ok(staged) => staged,
        Err(why) => return fail(why.as_str()),
    };
    let (warnings, hard_block) = inspect_plugin_install(&staged.dir);
    for warning in &warnings {
        println!("    \u{26a0} {}", warning);
    }
    if hard_block && !allow_untrusted_git_host {
        return fail("high-risk install patterns in the fetched tree; review them, then re-run with --allow-untrusted-git-host");
    }
    match hermes_agent::plugin_provenance::replace_subfolder(
        hermes_home,
        &staged.dir,
        path,
        &recorded,
        Some(&entry.sha),
    ) {
        Ok(updated) => {
            println!("    Updated: {} -> {}", old, shown(&entry.sha));
            print_recorded(path, &updated);
            Ok(Some(true))
        }
        Err(why) => {
            report_failed_update(staged, &why);
            Ok(Some(false))
        }
    }
}
