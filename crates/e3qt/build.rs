// SPDX-License-Identifier: MPL-2.0
use cxx_qt_build::{CxxQtBuilder, QmlModule};
fn main() {
    let builder = CxxQtBuilder::new_qml_module(QmlModule::new("E3mail.Engine").depend("QtQuick"))
        .files(["src/shim.rs", "src/start.rs", "src/qobjects.rs", "src/composer.rs", "src/setup.rs", "src/backups.rs"])
        .qt_module("Gui")
        .qt_module("Quick")
        .include_dir("cpp")
        .cpp_files([
            "cpp/FileIo.cpp",
            "cpp/Html.cpp",
            "cpp/InlineImages.cpp",
            "cpp/RichText.cpp",
            "cpp/Shim.cpp",
            "cpp/SignatureRange.cpp",
        ]);
    // The sources are UTF-8. MSVC reads them in the machine's code page
    // unless told, which CMake does for Qt's targets and nobody does here.
    // SAFETY: it adds a compiler flag, and touches nothing cxx-qt has set.
    #[allow(unsafe_code)]
    let builder = unsafe {
        builder.cc_builder(|cc| {
            cc.flag_if_supported("/utf-8");
        })
    };
    builder.build();
}
