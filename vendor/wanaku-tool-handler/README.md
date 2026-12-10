# Wanaku WASM tool-handler feature

This crate comes from Wanaku revision `986a171823bf9106bb1273974d91f170fce6c622`.
Core patches only this crate. Managed reconciliation preserves the compiled handler and
binding ID for unchanged definitions. It updates registry entries only when
their bindings change or need repair. See the accompanying Apache license.
