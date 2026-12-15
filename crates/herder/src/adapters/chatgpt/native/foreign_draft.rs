use super::*;

pub(super) const OPERATION: &str = concat!(
    "(() => {\n",
    include_str!("../model-picker.js"),
    include_str!("../composer.js"),
    include_str!("../foreign-draft.js"),
    "\nreturn useForeignDraft;\n})()"
);

impl ChatGptReader {
    pub(crate) async fn foreign_draft(
        &mut self,
        action: &str,
        text: Option<&str>,
        prior: Option<&str>,
    ) -> Result<Value, ChatGptReadError> {
        self.native(
            "foreignDraft",
            json!({"id":null,"action":action,"text":text,"prior":prior}),
        )
        .await
    }
}
