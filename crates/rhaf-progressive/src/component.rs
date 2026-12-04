use std::num::NonZeroU64;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{Catalog, DEFAULT_SEARCH_MAXIMUM, Dispatch, HostError};

#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical ABI export shim"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the canonical ABI fixes the generated parameter list"
)]
mod bindings {
    use super::Component;

    wit_bindgen::generate!({
        path: "wit",
        world: "tool-handler",
    });
    export!(Component);
}

use bindings::Guest;
use bindings::wanaku::tool_handler::{catalog, mcp, types};

struct Component;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct BindingInput {
    input: Value,
    #[serde(default = "default_maximum")]
    search_maximum: NonZeroU64,
}

const fn default_maximum() -> NonZeroU64 {
    DEFAULT_SEARCH_MAXIMUM
}

impl Guest for Component {
    fn handle(request: types::Request) -> Result<String, types::HostError> {
        let base = request
            .namespace
            .strip_suffix("-progressive")
            .filter(|base| !base.is_empty())
            .ok_or_else(|| {
                HostError::new("internal", "handler requires a progressive namespace")
            })?;
        let host = Host(format!("{base}-all"));
        let binding: BindingInput = decode(&request.arguments)?;
        let result = crate::handle(
            &host,
            &host,
            &request.name,
            binding.input,
            binding.search_maximum,
        )?;
        Ok(result.to_string())
    }
}

struct Host(String);

impl Catalog for Host {
    fn list_definitions(&self) -> Result<Vec<Value>, HostError> {
        #[derive(Deserialize)]
        struct Listing {
            tools: Vec<Value>,
        }
        let response = catalog::list_tools(&self.0)?;
        Ok(decode::<Listing>(&response)?.tools)
    }

    fn get_definition(&self, name: &str) -> Result<Value, HostError> {
        #[derive(Deserialize)]
        struct Lookup {
            definition: Value,
        }
        let response = catalog::get_tool(&self.0, name)?;
        Ok(decode::<Lookup>(&response)?.definition)
    }
}

impl Dispatch for Host {
    fn call_target(&self, name: &str, arguments: Map<String, Value>) -> Result<Value, HostError> {
        let response = mcp::call_tool(&self.0, name, &Value::Object(arguments).to_string())?;
        decode(&response)
    }
}

fn decode<T: serde::de::DeserializeOwned>(json: &str) -> Result<T, HostError> {
    serde_json::from_str(json)
        .map_err(|_| HostError::new("internal", "invalid JSON at the host boundary"))
}

impl From<types::HostError> for HostError {
    fn from(error: types::HostError) -> Self {
        Self {
            kind: error.kind,
            message: error.message,
            code: error.code,
        }
    }
}

impl From<HostError> for types::HostError {
    fn from(error: HostError) -> Self {
        Self {
            kind: error.kind,
            message: error.message,
            code: error.code,
        }
    }
}
