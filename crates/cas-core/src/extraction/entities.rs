//! Entity extraction from memory entries
//!
//! Extracts entities (people, projects, concepts, files, tools) and their
//! relationships from memory content using AI-powered analysis.

use cas_types::{Entity, EntityMention, EntityType, Entry};

/// Result of entity extraction from an entry
#[derive(Debug, Clone, Default)]
pub struct EntityExtractionResult {
    /// Extracted entities
    pub entities: Vec<ExtractedEntity>,
}

/// An extracted entity before storage
#[derive(Debug, Clone)]
pub struct ExtractedEntity {
    /// Entity name
    pub name: String,

    /// Entity type
    pub entity_type: EntityType,

    /// Alternative names/aliases found
    pub aliases: Vec<String>,

    /// Description from context
    pub description: Option<String>,

    /// Confidence score (0.0 - 1.0)
    pub confidence: f32,

    /// Position in the source text (character offset)
    pub position: Option<usize>,

    /// The matched text in the source
    pub matched_text: Option<String>,
}

impl ExtractedEntity {
    /// Convert to an Entity for storage
    pub fn to_entity(&self, id: String) -> Entity {
        let mut entity = Entity::new(id, self.name.clone(), self.entity_type);
        entity.aliases = self.aliases.clone();
        entity.description = self.description.clone();
        entity.confidence = self.confidence;
        entity
    }

    /// Create an EntityMention for linking to an entry
    pub fn to_mention(&self, entity_id: String, entry_id: String) -> EntityMention {
        let mut mention = EntityMention::new(entity_id, entry_id);
        mention.position = self.position;
        mention.matched_text = self.matched_text.clone();
        mention.confidence = self.confidence;
        mention
    }
}

/// Simple pattern-based entity extractor (no AI required)
///
/// Uses regex patterns to identify common entity types without AI.
pub struct PatternEntityExtractor {
    /// Minimum entity name length
    pub min_name_length: usize,
}

impl Default for PatternEntityExtractor {
    fn default() -> Self {
        Self { min_name_length: 2 }
    }
}

impl PatternEntityExtractor {
    /// Extract entities using simple patterns
    pub fn extract(&self, entry: &Entry) -> EntityExtractionResult {
        let mut result = EntityExtractionResult::default();
        let content = &entry.content;

        // Extract file paths
        for entity in self.extract_files(content) {
            result.entities.push(entity);
        }

        // Extract tool/technology names (common patterns)
        for entity in self.extract_tools(content) {
            result.entities.push(entity);
        }

        result
    }

    fn extract_files(&self, content: &str) -> Vec<ExtractedEntity> {
        let mut entities = Vec::new();

        // Match file paths like src/main.rs, ./config.toml, etc.
        // Simple pattern: word/word.ext or ./word.ext
        let file_pattern =
            regex::Regex::new(r"(?:^|\s)([.a-zA-Z0-9_/-]+\.[a-zA-Z0-9]{1,10})(?:\s|$|[,;:)])")
                .unwrap();

        for cap in file_pattern.captures_iter(content) {
            if let Some(m) = cap.get(1) {
                let path = m.as_str().to_string();
                // Filter out common non-file patterns
                if path.len() >= self.min_name_length
                    && !path.starts_with('.')
                    && !path.ends_with('.')
                    && path.contains('/')
                    || path.contains('.')
                {
                    entities.push(ExtractedEntity {
                        name: path.clone(),
                        entity_type: EntityType::File,
                        aliases: vec![],
                        description: None,
                        confidence: 0.8,
                        position: Some(m.start()),
                        matched_text: Some(path),
                    });
                }
            }
        }

        entities
    }

    fn extract_tools(&self, content: &str) -> Vec<ExtractedEntity> {
        let mut entities = Vec::new();

        // Common tools/technologies
        let tools = [
            ("Rust", "tool"),
            ("Python", "tool"),
            ("JavaScript", "tool"),
            ("TypeScript", "tool"),
            ("Go", "tool"),
            ("Docker", "tool"),
            ("Kubernetes", "tool"),
            ("PostgreSQL", "tool"),
            ("SQLite", "tool"),
            ("Redis", "tool"),
            ("Git", "tool"),
            ("GitHub", "organization"),
            ("npm", "tool"),
            ("cargo", "tool"),
            ("React", "tool"),
            ("Vue", "tool"),
            ("Node", "tool"),
            ("AWS", "organization"),
            ("Azure", "organization"),
            ("GCP", "organization"),
        ];

        let content_lower = content.to_lowercase();
        for (name, entity_type) in tools {
            if content_lower.contains(&name.to_lowercase()) {
                entities.push(ExtractedEntity {
                    name: name.to_string(),
                    entity_type: entity_type.parse().unwrap_or(EntityType::Tool),
                    aliases: vec![],
                    description: None,
                    confidence: 0.7,
                    position: content_lower.find(&name.to_lowercase()),
                    matched_text: Some(name.to_string()),
                });
            }
        }

        entities
    }
}

#[cfg(test)]
mod tests {
    use crate::extraction::entities::*;

    #[test]
    fn test_pattern_extractor_files() {
        let extractor = PatternEntityExtractor::default();
        let entry = Entry {
            id: "test".to_string(),
            content: "Modified src/main.rs and tests/cli_test.rs".to_string(),
            ..Default::default()
        };

        let result = extractor.extract(&entry);
        let file_entities: Vec<_> = result
            .entities
            .iter()
            .filter(|e| e.entity_type == EntityType::File)
            .collect();

        assert!(file_entities.len() >= 2);
    }

    #[test]
    fn test_pattern_extractor_tools() {
        let extractor = PatternEntityExtractor::default();
        let entry = Entry {
            id: "test".to_string(),
            content: "Using Rust and SQLite for the database layer".to_string(),
            ..Default::default()
        };

        let result = extractor.extract(&entry);
        let tool_names: Vec<_> = result.entities.iter().map(|e| e.name.as_str()).collect();

        assert!(tool_names.contains(&"Rust"));
        assert!(tool_names.contains(&"SQLite"));
    }

    #[test]
    fn test_extracted_entity_conversion() {
        let extracted = ExtractedEntity {
            name: "CAS".to_string(),
            entity_type: EntityType::Project,
            aliases: vec!["Coding Agent System".to_string()],
            description: Some("Memory system".to_string()),
            confidence: 0.9,
            position: Some(10),
            matched_text: Some("CAS".to_string()),
        };

        let entity = extracted.to_entity("ent-001".to_string());
        assert_eq!(entity.name, "CAS");
        assert_eq!(entity.entity_type, EntityType::Project);
        assert_eq!(entity.aliases, vec!["Coding Agent System"]);

        let mention = extracted.to_mention("ent-001".to_string(), "entry-001".to_string());
        assert_eq!(mention.entity_id, "ent-001");
        assert_eq!(mention.position, Some(10));
    }
}
