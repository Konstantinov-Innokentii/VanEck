//! Compiles a Core ML package for `build.sh`. Xcode's `coremlcompiler` does the
//! same, but the command line tools do not include it.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use objc2_core_ml::MLModel;
use objc2_foundation::{NSString, NSURL};

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [package, compiled] = &arguments[..] else {
        anyhow::bail!("usage: compile-model MODEL.mlpackage OUTPUT.mlmodelc");
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(package));
    #[expect(
        deprecated,
        reason = "the replacement is asynchronous, which a build step does not need"
    )]
    let result = unsafe { MLModel::compileModelAtURL_error(&url) };
    let temporary = result.map_err(|e| anyhow!("{}", e.localizedDescription()))?;
    let temporary = temporary
        .path()
        .context("the compiled model has no path")?
        .to_string();
    if Path::new(compiled).exists() {
        std::fs::remove_dir_all(compiled)?;
    }
    // The temporary folder may be on another volume, so copy instead of renaming.
    let copied = std::process::Command::new("/usr/bin/ditto")
        .args([&temporary, compiled])
        .status()?;
    anyhow::ensure!(copied.success(), "could not copy the compiled model");
    Ok(std::fs::remove_dir_all(&temporary)?)
}
