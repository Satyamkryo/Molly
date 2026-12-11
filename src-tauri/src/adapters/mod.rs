//! Generation adapters: small modules that translate one external
//! generation server into Molly's [`GenerationProvider`](crate::tools::GenerationProvider)
//! shape. Each adapter is tracked and accepted separately; nothing
//! here claims a real generation until one is verified end to end.

pub mod comfyui;
pub mod openai_images;
