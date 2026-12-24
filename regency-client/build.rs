//! D14 / D42: prost-generated client from the same `.proto` as api (same
//! wire format; no Google protobuf runtime in WASM or in the CLI). Every
//! message is `Serialize` (regencyctl's `-o json|yaml`).

fn main() {
    println!("cargo:rerun-if-changed=../regencylib/proto/regency/v1/api.proto");
    println!("cargo:rerun-if-changed=../regencylib/proto/regency/v1/runbook.proto");
    tonic_prost_build::configure()
        .build_server(false)
        .build_transport(false)
        .type_attribute(".", "#[derive(serde::Serialize)]")
        .compile_protos(
            &["../regencylib/proto/regency/v1/api.proto"],
            &["../regencylib/proto"],
        )
        .expect("compile api.proto");
}
