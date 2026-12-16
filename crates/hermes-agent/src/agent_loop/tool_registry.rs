
// ---------------------------------------------------------------------------
// ToolRegistry
// ---------------------------------------------------------------------------

/// A single tool entry in the registry.
#[derive(Clone)]
pub struct ToolEntry {
    /// The tool's JSON Schema descriptor.
    pub schema: ToolSchema,
    /// A handler function: takes a JSON Value and returns the tool output string.
    pub handler: Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>,
}

impl std::fmt::Debug for ToolEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolEntry")
            .field("schema", &self.schema)
            .field("handler", &"<function>")
            .finish()
    }
}

/// A simple registry mapping tool names to their schemas and handlers.
///
/// The full-featured implementation lives in `hermes-tools`; this minimal
/// version exists so the agent loop can be tested and used independently.
#[derive(Debug, Clone)]
pub struct ToolRegistry {
    tools: HashMap<String, ToolEntry>,
}

impl ToolRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
        }
    }

    /// Register a tool.
    pub fn register(
        &mut self,
        name: impl Into<String>,
        schema: ToolSchema,
        handler: Arc<dyn Fn(Value) -> Result<String, ToolError> + Send + Sync>,
    ) {
        self.tools
            .insert(name.into(), ToolEntry { schema, handler });
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<&ToolEntry> {
        self.tools.get(name)
    }

    /// Prefer a full case-insensitive match. Never let map order break a tie.
    fn unambiguous_name(&self, requested: &str) -> Option<&str> {
        if requested.trim().is_empty() {
            return None;
        }
        let target = requested.to_lowercase();
        let mut full = None;
        let mut partial = None;
        let mut ambiguous = false;
        for name in self.tools.keys() {
            let lower = name.to_lowercase();
            if lower == target {
                if full.replace(name.as_str()).is_some() {
                    return None;
                }
            } else if !lower.trim().is_empty()
                && (lower.contains(&target) || target.contains(&lower))
            {
                ambiguous |= partial.replace(name.as_str()).is_some();
            }
        }
        full.or(partial.filter(|_| !ambiguous))
    }

    /// Return all registered tool schemas.
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools.values().map(|e| e.schema.clone()).collect()
    }

    /// Return all registered tool names.
    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    /// Keep only the tools named in `offered`, the list a run shows the
    /// model, so a run given no list of its own (the background review, a
    /// sub-agent) cannot reach a tool that list leaves out.
    pub fn retain_offered(&mut self, offered: &[ToolSchema]) {
        let allowed: std::collections::HashSet<&str> =
            offered.iter().map(|schema| schema.name.as_str()).collect();
        self.tools
            .retain(|name, _| allowed.contains(name.as_str()));
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

