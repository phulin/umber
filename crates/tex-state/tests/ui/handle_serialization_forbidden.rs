use serde::de::DeserializeOwned;
use serde::Serialize;
use tex_state::page_node_arena::PageListId;
use tex_state::{DefinitionRef, GlueId, ProvenanceId, TokenListId};

fn require_deserialize<T: DeserializeOwned>() {}
fn require_serialize<T: Serialize>() {}

fn main() {
    require_deserialize::<DefinitionRef>();
    require_deserialize::<TokenListId>();
    require_deserialize::<GlueId>();
    require_deserialize::<ProvenanceId>();
    require_deserialize::<PageListId>();

    require_serialize::<DefinitionRef>();
    require_serialize::<TokenListId>();
    require_serialize::<GlueId>();
    require_serialize::<ProvenanceId>();
    require_serialize::<PageListId>();
}
