use prost::Message as _;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=../proto/krakozhia.binpb");
    let bytes = std::fs::read("../proto/krakozhia.binpb")?;
    let fds = tonic_prost_build::FileDescriptorSet::decode(bytes.as_slice())?;
    let mut config = tonic_prost_build::Config::new();
    config.type_attribute(".", "#[allow(clippy::all)]");
    tonic_prost_build::configure()
        .build_server(true)
        .generate_default_stubs(true)
        .compile_fds_with_config(fds, config)?;
    Ok(())
}
