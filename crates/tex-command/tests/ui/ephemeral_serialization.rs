use serde::{Serialize, de::DeserializeOwned};
use tex_command::{CommandProcessor, CurrentCommand};

fn assert_owned_snapshot<T: Serialize + DeserializeOwned>() {}

fn assert_current_command_is_not_serializable() {
    assert_owned_snapshot::<CurrentCommand>();
}

fn assert_processor_is_not_serializable() {
    assert_owned_snapshot::<CommandProcessor<'static, 'static>>();
}

fn main() {}
