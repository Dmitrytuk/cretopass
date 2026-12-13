use std::borrow::Cow;
use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::theming::texts;

/// The type of an extra field attached to a node.
#[derive(Debug, Clone, Serialize, Deserialize, Zeroize)]
pub enum FieldType {
    Login,
    Password,
    Custom(String),
}

impl FieldType {
    /// The display label for this field type.
    ///
    /// Only the `Custom` variant allocates; the others return a `'static` str.
    pub fn label(&self) -> Cow<'_, str> {
        match self {
            FieldType::Login => Cow::Borrowed(texts::FIELD_LOGIN),
            FieldType::Password => Cow::Borrowed(texts::FIELD_PASSWORD),
            FieldType::Custom(name) => Cow::Borrowed(name),
        }
    }

    /// The wire label used by import/export formats.
    ///
    /// Custom fields are prefixed with `custom:` so they round-trip
    /// unambiguously and cannot be confused with the built-in `Login` and
    /// `Password` types (e.g. a custom field literally named `Login`).
    pub fn wire_label(&self) -> Cow<'_, str> {
        match self {
            FieldType::Login => Cow::Borrowed(texts::FIELD_LOGIN),
            FieldType::Password => Cow::Borrowed(texts::FIELD_PASSWORD),
            FieldType::Custom(name) => Cow::Owned(format!("custom:{name}")),
        }
    }

    /// Parses a wire label back into a [`FieldType`].
    pub fn from_wire_label(s: &str) -> Self {
        match s {
            texts::FIELD_LOGIN => FieldType::Login,
            texts::FIELD_PASSWORD => FieldType::Password,
            other => match other.strip_prefix("custom:") {
                Some(name) => FieldType::Custom(name.to_string()),
                None => FieldType::Custom(other.to_string()),
            },
        }
    }

    /// Returns the value string to display.
    ///
    /// Password fields are masked as `*****`; all other types show the raw value.
    pub fn display_value<'a>(&self, value: &'a str) -> Cow<'a, str> {
        match self {
            FieldType::Password => Cow::Borrowed(texts::PASSWORD_MASK),
            _ => Cow::Borrowed(value),
        }
    }
}

/// A single extra field (login, password, or custom) on a node.
#[derive(Debug, Clone, Serialize, Deserialize, Zeroize)]
pub struct ExtraField {
    pub field_type: FieldType,
    pub value: String,
}

impl ExtraField {
    /// Creates a Description field: a `Custom` field labelled "Description".
    ///
    /// Node descriptions are ordinary extra fields; this is the canonical way
    /// to build one.
    pub fn description(value: impl Into<String>) -> Self {
        Self {
            field_type: FieldType::Custom(texts::FIELD_ITEM_DESC.to_string()),
            value: value.into(),
        }
    }
}

/// Prepends a legacy `description` (when non-empty) to `extra_fields` as a
/// Description field.
///
/// Older vaults and interchange files stored the description in a dedicated
/// slot instead of an extra field. Importers call this so those descriptions
/// survive the move to the uniform extra-field model. An empty or absent
/// description produces no field.
pub fn migrate_legacy_description(description: Option<&str>, extra_fields: &mut Vec<ExtraField>) {
    if let Some(desc) = description
        && !desc.is_empty()
    {
        extra_fields.insert(0, ExtraField::description(desc));
    }
}

/// A node in the tree with a unique identifier, display name, optional extra
/// fields, and optional children.
///
/// The node's description is an ordinary [`ExtraField`]; see
/// [`ExtraField::description`]. Deserialization migrates a legacy top-level
/// `description` key into an extra field for backward compatibility.
#[derive(Debug, Clone, Serialize, Zeroize)]
pub struct Node {
    #[zeroize(skip)]
    pub id: Uuid,
    pub name: String,
    pub extra_fields: Vec<ExtraField>,
    pub children: Vec<Node>,
}

/// Helper mirroring [`Node`] with the legacy `description` key for
/// deserialization; not part of the public model.
#[derive(Deserialize)]
struct NodeRepr {
    id: Uuid,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    extra_fields: Vec<ExtraField>,
    #[serde(default)]
    children: Vec<Node>,
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let repr = NodeRepr::deserialize(deserializer)?;
        let mut extra_fields = repr.extra_fields;
        migrate_legacy_description(repr.description.as_deref(), &mut extra_fields);
        Ok(Node {
            id: repr.id,
            name: repr.name,
            extra_fields,
            children: repr.children,
        })
    }
}

impl Node {
    /// Creates a leaf node with the given name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            extra_fields: Vec::new(),
            children: Vec::new(),
        }
    }

    /// Creates a branch node with pre-populated children.
    ///
    /// Test-only: the app builds its tree from import parsing or the Home
    /// screen, and never needs a pre-filled branch up front.
    #[cfg(test)]
    pub fn with_children(name: impl Into<String>, children: Vec<Node>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            extra_fields: Vec::new(),
            children,
        }
    }

    /// Returns `true` if the node has no children (a leaf node).
    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    /// Appends a child node to this node's children.
    pub fn add_child(&mut self, child: Node) {
        self.children.push(child);
    }

    /// Recursively finds a descendant node by [`Uuid`], returning a shared
    /// reference to it.
    pub fn find(&self, id: Uuid) -> Option<&Node> {
        if self.id == id {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find(id) {
                return Some(found);
            }
        }
        None
    }

    /// Recursively finds a descendant node by [`Uuid`], returning a mutable
    /// reference to it.
    pub fn find_mut(&mut self, id: Uuid) -> Option<&mut Node> {
        if self.id == id {
            return Some(self);
        }
        for child in &mut self.children {
            if let Some(found) = child.find_mut(id) {
                return Some(found);
            }
        }
        None
    }

    /// Returns `true` when every node in this subtree has a distinct id.
    ///
    /// This is the vault-wide uniqueness invariant as long as it is called on the
    /// root: ids address nodes, so two nodes sharing one id make edits ambiguous.
    /// The check walks the subtree in depth-first pre-order and stops at the first
    /// repeated id.
    pub fn ids_are_unique(&self) -> bool {
        fn walk(node: &Node, seen: &mut HashSet<Uuid>) -> bool {
            if !seen.insert(node.id) {
                return false;
            }
            node.children.iter().all(|child| walk(child, seen))
        }
        walk(self, &mut HashSet::new())
    }

    /// Gives every node in this subtree a fresh id, preserving names, fields,
    /// children and their order, and returns how many ids changed.
    ///
    /// Import uses this so an imported tree does not carry the source tree's ids
    /// into the open vault: an interchange file's ids are meaningless inside
    /// another vault. Even here the fresh ids are checked against each other, so
    /// the result is unique by construction rather than by probability; the
    /// load-time heal and the assertion at the file-write chokepoint are the
    /// absolute backstop (ADR 0028).
    pub fn remint_all_ids(&mut self) -> usize {
        let mut seen = HashSet::new();
        let mut reminted = 0;
        self.visit_mut(&mut |node| {
            node.id = fresh_id(&mut seen);
            reminted += 1;
        });
        reminted
    }

    /// Remints only the ids that repeat an earlier node's id, keeping the first
    /// occurrence of each id, and returns how many nodes were reminted.
    ///
    /// This heals a vault that already contains duplicates (a legacy or
    /// hand-crafted file) without disturbing the identity of any node that was
    /// not duplicated. The walk is depth-first pre-order — the same order
    /// [`Node::find`] addresses nodes — so "first occurrence" is well defined.
    /// Names, fields, structure and order are untouched.
    pub fn remint_duplicate_ids(&mut self) -> usize {
        let mut seen = HashSet::new();
        let mut reminted = 0;
        // `insert` returns false on a duplicate and leaves the set unchanged, so
        // the first occurrence of each id is kept exactly once.
        self.visit_mut(&mut |node| {
            if !seen.insert(node.id) {
                node.id = fresh_id(&mut seen);
                reminted += 1;
            }
        });
        reminted
    }

    /// Visits every node in this subtree depth-first pre-order, mutably.
    fn visit_mut(&mut self, visit: &mut impl FnMut(&mut Node)) {
        visit(self);
        for child in &mut self.children {
            child.visit_mut(visit);
        }
    }
}

/// A fresh v4 id that is not already in `seen`, inserted into it.
///
/// A v4 collision is astronomically unlikely, but looping keeps the uniqueness
/// invariant absolute rather than probable (ADR 0028).
fn fresh_id(seen: &mut HashSet<Uuid>) -> Uuid {
    loop {
        let id = Uuid::new_v4();
        if seen.insert(id) {
            return id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_json(description: Option<&str>, extra_fields: &str) -> String {
        let desc = match description {
            Some(d) => format!(r#""description":"{d}","#),
            None => String::new(),
        };
        format!(
            r#"{{"id":"00000000-0000-0000-0000-000000000000","name":"N",{desc}"extra_fields":[{extra_fields}],"children":[]}}"#
        )
    }

    #[test]
    fn legacy_description_migrates_to_leading_extra_field() {
        let node: Node = serde_json::from_str(&legacy_json(Some("hello"), "")).unwrap();
        assert_eq!(node.extra_fields.len(), 1);
        assert_eq!(node.extra_fields[0].value, "hello");
        match &node.extra_fields[0].field_type {
            FieldType::Custom(name) => assert_eq!(name, "Description"),
            other => panic!("expected Custom, got {other:?}"),
        }
    }

    #[test]
    fn legacy_empty_description_produces_no_field() {
        let node: Node = serde_json::from_str(&legacy_json(Some(""), "")).unwrap();
        assert!(node.extra_fields.is_empty());
    }

    #[test]
    fn absent_description_produces_no_field() {
        let node: Node = serde_json::from_str(&legacy_json(None, "")).unwrap();
        assert!(node.extra_fields.is_empty());
    }

    #[test]
    fn legacy_description_is_prepended_before_existing_fields() {
        let existing = r#"{"field_type":"Login","value":"u"}"#;
        let node: Node = serde_json::from_str(&legacy_json(Some("first"), existing)).unwrap();
        assert_eq!(node.extra_fields.len(), 2);
        assert_eq!(node.extra_fields[0].value, "first");
        assert_eq!(node.extra_fields[1].value, "u");
    }

    #[test]
    fn new_json_has_no_description_key() {
        let mut node = Node::new("N");
        node.extra_fields.push(ExtraField::description("d"));
        let json = serde_json::to_string(&node).unwrap();
        assert!(!json.contains("description"));
        let decoded: Node = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.extra_fields.len(), 1);
        assert_eq!(decoded.extra_fields[0].value, "d");
    }

    /// Collects every id in depth-first pre-order, the order the heal walks.
    fn ids_dfs(node: &Node) -> Vec<Uuid> {
        let mut ids = vec![node.id];
        for child in &node.children {
            ids.extend(ids_dfs(child));
        }
        ids
    }

    #[test]
    fn ids_are_unique_true_for_a_fresh_tree() {
        let root = Node::with_children("Root", vec![Node::new("A"), Node::new("B")]);
        assert!(root.ids_are_unique());
    }

    #[test]
    fn ids_are_unique_false_for_a_duplicate() {
        let mut root = Node::new("Root");
        let mut twin = Node::new("Twin");
        twin.id = root.id;
        root.add_child(twin);
        assert!(!root.ids_are_unique());
    }

    /// The duplicate can be in two different branches, not only parent/child —
    /// the property is subtree-wide, not per-branch.
    #[test]
    fn ids_are_unique_false_for_same_id_in_two_branches() {
        let shared = Uuid::new_v4();
        let mut left = Node::new("L");
        left.id = shared;
        let mut right = Node::new("R");
        right.id = shared;
        let mut root = Node::with_children("Root", vec![Node::with_children("A", vec![left])]);
        root.children.push(Node::with_children("B", vec![right]));

        assert!(!root.ids_are_unique());
        assert_eq!(root.remint_duplicate_ids(), 1);
        assert!(root.ids_are_unique());
    }

    #[test]
    fn remint_all_ids_changes_every_id_and_keeps_structure() {
        let mut root = Node::with_children("Root", vec![Node::new("A"), Node::new("B")]);
        let before = ids_dfs(&root);
        let reminted = root.remint_all_ids();
        let after = ids_dfs(&root);

        assert_eq!(reminted, before.len(), "every node is reminted");
        assert!(root.ids_are_unique());
        assert_eq!(before.len(), after.len());
        for (old, new) in before.iter().zip(&after) {
            assert_ne!(old, new);
        }
        assert_eq!(root.name, "Root");
        assert_eq!(root.children[0].name, "A");
        assert_eq!(root.children[1].name, "B");
    }

    #[test]
    fn remint_duplicate_ids_keeps_the_first_and_remints_the_rest() {
        let mut root = Node::new("Root");
        let first_id = root.id;
        let mut twin = Node::new("Twin");
        twin.id = first_id;
        root.add_child(twin);

        let reminted = root.remint_duplicate_ids();

        assert_eq!(reminted, 1);
        assert!(root.ids_are_unique());
        // The first occurrence (the root) keeps its identity.
        assert_eq!(root.id, first_id);
        assert_ne!(root.children[0].id, first_id);
        assert_eq!(root.children[0].name, "Twin");
    }

    #[test]
    fn remint_duplicate_ids_is_a_noop_when_unique() {
        let mut root = Node::with_children("Root", vec![Node::new("A"), Node::new("B")]);
        let before = ids_dfs(&root);
        assert_eq!(root.remint_duplicate_ids(), 0);
        assert_eq!(ids_dfs(&root), before);
    }

    #[test]
    fn remint_duplicate_ids_handles_deep_and_multiple_groups() {
        // Two distinct duplicate groups, one nested deep in the tree.
        let mut root = Node::new("Root");
        let mut a = Node::new("A");
        let mut b = Node::new("B");
        b.id = a.id; // group 1: A and B share an id
        let mut deep = Node::new("Deep");
        deep.id = root.id; // group 2: Deep duplicates the root
        a.add_child(deep);
        root.add_child(a);
        root.add_child(b);

        let root_id = root.id;
        let a_id = root.children[0].id;
        let reminted = root.remint_duplicate_ids();

        assert_eq!(reminted, 2);
        assert!(root.ids_are_unique());
        assert_eq!(root.id, root_id); // first occurrence kept
        assert_eq!(root.children[0].id, a_id); // first occurrence kept
        assert_eq!(root.children[0].children[0].name, "Deep");
        assert_eq!(root.children[1].name, "B");
    }

    #[test]
    fn remint_duplicate_ids_counts_each_extra_occurrence() {
        // Three occurrences of one id (as in the issue #7 artifact): the first
        // is kept, the other two are reminted.
        let mut root = Node::new("Root");
        let id = root.id;
        let mut a = Node::new("A");
        a.id = id;
        let mut b = Node::new("B");
        b.id = id;
        root.add_child(a);
        root.add_child(b);

        assert_eq!(root.remint_duplicate_ids(), 2);
        assert!(root.ids_are_unique());
        assert_eq!(root.id, id);
    }
}
