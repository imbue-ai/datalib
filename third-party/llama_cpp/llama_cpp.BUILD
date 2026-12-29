# BUILD file injected by MODULE.bazel into the @llama_cpp external repo.
#
# ggml with its CPU backend only, and libllama over it: what the search
# index's embedder needs to run one GGUF embedding model. The source lists
# follow ggml/src/CMakeLists.txt, ggml/src/ggml-cpu/CMakeLists.txt and
# src/CMakeLists.txt at the pinned release; a bump re-reads them.
# On macOS, Metal too, with its shader source embedded in the binary; on
# Linux x86_64, CUDA as a module built apart (at the end of this file).
# Left out: every other GPU backend, OpenMP, Accelerate and KleidiAI (a
# second download), and the tools under common/ and tools/ but the
# multimodal library, tools/mtmd.

load("@rules_cc//cc:cc_library.bzl", "cc_library")
load("@rules_cc//cc:cc_shared_library.bzl", "cc_shared_library")
load("@rules_cuda//cuda:defs.bzl", "cuda_library")
load("@@//third-party/llama_cpp:shared_libraries.bzl", "shared_libraries")

GGML_VERSION = "1.0.0"

LLAMA_VERSION = "1.0.0"

LLAMA_RELEASE = "b12418"

# What upstream's CMake writes from ggml-version.h.in and
# llama-version.h.in.
genrule(
    name = "version_headers",
    outs = [
        "generated/ggml-version.h",
        "generated/llama-version.h",
    ],
    cmd = " && ".join([
        "printf '#pragma once\\n#define GGML_VERSION \"%s\"\\n#define GGML_COMMIT \"%s\"\\n' " +
        GGML_VERSION + " " + LLAMA_RELEASE + " > $(location generated/ggml-version.h)",
        "printf '#pragma once\\n#define LLAMA_VERSION \"%s\"\\n#define LLAMA_COMMIT \"%s\"\\n' " +
        LLAMA_VERSION + " " + LLAMA_RELEASE + " > $(location generated/llama-version.h)",
    ]),
)

cc_library(
    name = "version",
    hdrs = [":version_headers"],
    includes = ["generated"],
)

# The fully-static release builds (//platforms:musl).
config_setting(
    name = "musl",
    constraint_values = [
        "@@//platforms:musl",
        "@platforms//os:linux",
    ],
)

COMMON_COPTS = [
    # Numeric loops; at fastbuild's -O0 an embedding takes many times as long.
    "-O3",
    "-DNDEBUG",
    # Linked into Rust binaries, which link as PIE on Linux.
    "-fPIC",
    "-w",
] + select({
    "@platforms//os:macos": ["-D_DARWIN_C_SOURCE"],
    "@platforms//os:linux": ["-D_GNU_SOURCE"],
    "//conditions:default": [],
}) + ["-D_XOPEN_SOURCE=600"]

# llama.cpp uses getenv, atoi and errno without including <cstdlib> or
# <cerrno>, which libstdc++ and Apple's libc++ bring in by the way and
# LLVM's libc++, the Linux toolchain's, does not.
CXXOPTS = [
    "-std=c++17",
    "-include",
    "cstdlib",
    "-include",
    "cerrno",
]

# ggml picks its x86 kernels at compile time, by these flags. Without them
# x86_64 gets the SSE2 baseline and an embedding runs tens of times slower.
# They are upstream's non-native default (GGML_NATIVE=OFF in
# ggml/src/ggml-cpu/CMakeLists.txt): x86-64-v3, so a CPU without AVX2
# (before Haswell, 2013) cannot run the binary.
X86_COPTS = select({
    "@platforms//cpu:x86_64": [
        "-msse4.2",
        "-mf16c",
        "-mfma",
        "-mbmi2",
        "-mavx",
        "-mavx2",
        "-DGGML_SSE42",
        "-DGGML_F16C",
        "-DGGML_FMA",
        "-DGGML_BMI2",
        "-DGGML_AVX",
        "-DGGML_AVX2",
    ],
    "//conditions:default": [],
})

ARCH_SRCS = select({
    "@platforms//cpu:aarch64": [
        "ggml/src/ggml-cpu/arch/arm/quants.c",
        "ggml/src/ggml-cpu/arch/arm/repack.cpp",
    ],
    "@platforms//cpu:x86_64": [
        "ggml/src/ggml-cpu/arch/x86/quants.c",
        "ggml/src/ggml-cpu/arch/x86/repack.cpp",
    ],
})

# ggml-metal's Objective-C, compiled as such through cc_library, which does
# not take a `.m`: each file is copied under a `.c` name and built with
# `-x objective-c`, in a library of its own so the flag reaches nothing else.
METAL_OBJC = [
    "ggml-metal-device",
    "ggml-metal-context",
]

[
    genrule(
        name = "copy_" + name,
        srcs = ["ggml/src/ggml-metal/%s.m" % name],
        outs = ["ggml/src/ggml-metal/%s_objc.c" % name],
        cmd = "cp $< $@",
    )
    for name in METAL_OBJC
]

METAL_KERNELS = glob(
    ["ggml/src/ggml-metal/kernels/*.metal"],
    exclude = [
        "ggml/src/ggml-metal/kernels/fa_common.metal",
        "ggml/src/ggml-metal/kernels/fa_vec_common.metal",
    ],
)

genrule(
    name = "metal_embed",
    srcs = METAL_KERNELS + glob([
        "ggml/src/ggml-metal/kernels/*.h",
        "ggml/src/ggml-metal/kernels/fa_common.metal",
        "ggml/src/ggml-metal/kernels/fa_vec_common.metal",
    ]) + [
        "ggml/src/ggml-common.h",
        "ggml/src/ggml-metal/ggml-metal-impl.h",
    ],
    outs = ["ggml/src/ggml-metal/ggml-metal-embed.s"],
    cmd = " ".join([
        "python3 $(execpath @@//third-party/llama_cpp:embed_metal.py)",
        "$$(dirname $(execpath ggml/src/ggml-metal/kernels/common.h))",
        "$(execpath ggml/src/ggml-common.h)",
        "$(execpath ggml/src/ggml-metal/ggml-metal-impl.h)",
        "$@",
    ] + ["$(execpath %s)" % k for k in METAL_KERNELS]),
    tools = ["@@//third-party/llama_cpp:embed_metal.py"],
)

cc_library(
    name = "ggml_headers",
    hdrs = glob([
        "ggml/include/*.h",
        "ggml/src/*.h",
        "ggml/src/ggml-metal/*.h",
    ]),
    includes = [
        "ggml/include",
        "ggml/src",
        "ggml/src/ggml-metal",
    ],
)

cc_library(
    name = "ggml_metal_objc",
    srcs = [":copy_" + name for name in METAL_OBJC],
    copts = COMMON_COPTS + [
        "-x",
        "objective-c",
        "-DGGML_METAL_EMBED_LIBRARY",
    ],
    target_compatible_with = ["@platforms//os:macos"],
    deps = [":ggml_headers"],
)

METAL_SRCS = select({
    "@platforms//os:macos": [
        "ggml/src/ggml-metal/ggml-metal.cpp",
        "ggml/src/ggml-metal/ggml-metal-device.cpp",
        "ggml/src/ggml-metal/ggml-metal-common.cpp",
        "ggml/src/ggml-metal/ggml-metal-ops.cpp",
        "ggml/src/ggml-metal/ggml-metal-fusion.cpp",
        "ggml/src/ggml-metal/ggml-metal-tuning.cpp",
        ":metal_embed",
    ],
    "//conditions:default": [],
})

cc_library(
    name = "ggml",
    srcs = [
        "ggml/src/ggml.c",
        "ggml/src/ggml.cpp",
        "ggml/src/ggml-alloc.c",
        "ggml/src/ggml-backend.cpp",
        "ggml/src/ggml-backend-meta.cpp",
        "ggml/src/ggml-opt.cpp",
        "ggml/src/ggml-threading.cpp",
        "ggml/src/ggml-quants.c",
        "ggml/src/gguf.cpp",
        "ggml/src/ggml-backend-dl.cpp",
        "ggml/src/ggml-backend-reg.cpp",
        "ggml/src/ggml-cpu/ggml-cpu.c",
        "ggml/src/ggml-cpu/ggml-cpu.cpp",
        "ggml/src/ggml-cpu/repack.cpp",
        "ggml/src/ggml-cpu/hbm.cpp",
        "ggml/src/ggml-cpu/quants.c",
        "ggml/src/ggml-cpu/traits.cpp",
        "ggml/src/ggml-cpu/amx/amx.cpp",
        "ggml/src/ggml-cpu/amx/mmq.cpp",
        "ggml/src/ggml-cpu/tiled/tiled.cpp",
        "ggml/src/ggml-cpu/tiled/tiled-kernel.cpp",
        "ggml/src/ggml-cpu/binary-ops.cpp",
        "ggml/src/ggml-cpu/unary-ops.cpp",
        "ggml/src/ggml-cpu/vec.cpp",
        "ggml/src/ggml-cpu/ops.cpp",
        "ggml/src/ggml-cpu/llamafile/sgemm.cpp",
    ] + ARCH_SRCS + METAL_SRCS + glob([
        "ggml/src/*.h",
        "ggml/src/ggml-cpu/**/*.h",
        "ggml/src/ggml-metal/*.h",
    ]),
    hdrs = glob(["ggml/include/*.h"]),
    conlyopts = ["-std=gnu11"],
    copts = COMMON_COPTS + [
        "-DGGML_USE_LLAMAFILE",
        "-DGGML_USE_CPU_REPACK",
    ] + X86_COPTS + select({
        "@platforms//os:macos": ["-DGGML_METAL_EMBED_LIBRARY"],
        "//conditions:default": [],
    }),
    cxxopts = CXXOPTS,
    defines = ["GGML_USE_CPU"] + select({
        "@platforms//os:macos": ["GGML_USE_METAL"],
        "//conditions:default": [],
    }),
    includes = [
        "ggml/include",
        "ggml/src",
        "ggml/src/ggml-cpu",
    ],
    # rustc drives the final link. The host toolchains add the C++ runtime
    # to it; the musl one does not, and its link is static, takes no
    # default libraries, and ends in -Bdynamic, where a bare -l finds a
    # .so. So name the archives, after the C++ runtime what it calls:
    # libc, and libgcc's helpers (aarch64's outline atomics among them).
    # The glibc link is the LLVM toolchain's, whose compiler-rt carries
    # those helpers and comes last on the line, so it names none.
    linkopts = select({
        ":musl": [
            "-l:libstdc++.a",
            "-l:libc.a",
            "-l:libgcc.a",
        ],
        "@platforms//os:linux": [
            "-lpthread",
            "-ldl",
            "-lm",
            # For libggml-cuda.so, which takes ggml from the program
            # that loads it (below).
            "-Wl,--dynamic-list=$(execpath @@//third-party/llama_cpp:ggml_exports.dynlist)",
        ],
        "@platforms//os:macos": [
            "-framework",
            "Foundation",
            "-framework",
            "Metal",
            "-framework",
            "MetalKit",
        ],
        # The CPU's name, which ggml reads from the registry.
        "@platforms//os:windows": ["-ladvapi32"],
        "//conditions:default": [],
    }),
    additional_linker_inputs = ["@@//third-party/llama_cpp:ggml_exports.dynlist"],
    visibility = ["//visibility:public"],
    # Whole, so a part of ggml that only libggml-cuda.so calls is still
    # there to export.
    alwayslink = True,
    deps = [":version"] + select({
        "@platforms//os:macos": [":ggml_metal_objc"],
        "//conditions:default": [],
    }),
)

cc_library(
    name = "llama",
    srcs = glob([
        "src/*.cpp",
        "src/*.h",
        "src/models/*.cpp",
        "src/models/*.h",
    ]),
    hdrs = [
        "include/llama.h",
        "include/llama-cpp.h",
    ],
    copts = COMMON_COPTS,
    cxxopts = CXXOPTS,
    includes = [
        "include",
        "src",
    ],
    visibility = ["//visibility:public"],
    deps = [
        ":ggml",
        ":version",
    ],
)

# The hashes mtmd names an image by (vendor/hash/CMakeLists.txt). sha1.c is
# C++, for the namespace it lives in, so it is copied under a `.cpp` name.
genrule(
    name = "copy_sha1",
    srcs = ["vendor/hash/sha1/sha1.c"],
    outs = ["vendor/hash/sha1/sha1_cxx.cpp"],
    cmd = "cp $< $@",
)

cc_library(
    name = "vendor_hash",
    srcs = [
        "vendor/hash/hash.cpp",
        ":copy_sha1",
        "vendor/hash/sha256/sha256.c",
        "vendor/hash/xxhash/xxhash.c",
        "vendor/hash/rotate-bits/rotate-bits.h",
        "vendor/hash/sha1/sha1.h",
        "vendor/hash/sha256/sha256.h",
        "vendor/hash/xxhash/xxhash.h",
    ],
    hdrs = ["vendor/hash/hash.h"],
    copts = COMMON_COPTS,
    cxxopts = CXXOPTS,
    includes = [
        "vendor",
        "vendor/hash",
        # For the copy of sha1.c, which includes "sha1.h" beside it.
        "vendor/hash/sha1",
    ],
)

# The header-only image and audio decoders mtmd's helpers compile in.
cc_library(
    name = "vendor_headers",
    hdrs = [
        "vendor/miniaudio/miniaudio.h",
        "vendor/stb/stb_image.h",
    ],
    includes = ["vendor"],
    visibility = ["//visibility:public"],
)

# The multimodal library (tools/mtmd/CMakeLists.txt): an image projector's
# GGUF, an image decoded and cut into the model's tokens, and those tokens
# evaluated beside text. Its core sources but the ffmpeg video helper,
# which needs a subprocess and ffmpeg, and every model's graph.
cc_library(
    name = "mtmd",
    srcs = glob(
        [
            "tools/mtmd/*.cpp",
            "tools/mtmd/*.h",
            "tools/mtmd/models/*.cpp",
            "tools/mtmd/models/*.h",
            "tools/mtmd/debug/mtmd-debug.h",
            # Included as "../src/llama-ext.h".
            "src/llama-ext.h",
        ],
        exclude = [
            "tools/mtmd/deprecation-warning.cpp",
            "tools/mtmd/mtmd-cli.cpp",
            "tools/mtmd/mtmd-helper-video-ffmpeg.cpp",
        ],
    ),
    hdrs = [
        "tools/mtmd/mtmd.h",
        "tools/mtmd/mtmd-helper.h",
    ],
    # -UDEBUG: Apple's toolchain's -DDEBUG breaks mtmd-audio.cpp's `constexpr bool DEBUG`.
    copts = COMMON_COPTS + [
        "-D_USE_MATH_DEFINES",
        "-UDEBUG",
    ],
    cxxopts = CXXOPTS,
    includes = ["tools/mtmd"],
    visibility = ["//visibility:public"],
    deps = [
        ":llama",
        ":vendor_hash",
        ":vendor_headers",
    ],
)

# The CUDA backend as a module, libggml-cuda.so, that a gnu build loads
# with ggml_backend_load when there is a GPU
# (docs/dev/embed_on_modal.md). Upstream links such a module against
# a shared libggml-base.so; ours leaves ggml's symbols undefined and takes
# them from the program that loads it, whose ggml is linked in statically
# and exported (`ggml`'s linkopts above), so the process holds one ggml
# and the binaries stay self-contained. The module needs the host's
# libcuda.so.1 and cuBLAS (libcublas.so.12, libcublasLt.so.12); the CUDA
# runtime is linked in. Linux x86_64 only.

LINUX_X86_64 = [
    "@platforms//os:linux",
    "@platforms//cpu:x86_64",
]

# The fattn-vec instances upstream builds by default (GGML_CUDA_FA_QUANTS in
# ggml/CMakeLists.txt), and the GGML_CUDA_FA_<K>_<V> define for every pair
# of FA_TYPES that says whether it was built, as ggml/cmake/common.cmake
# writes them. Upstream's GGML_CUDA_FA_QUANTS string define, which only
# names the list in the backend's feature report, is left out: nvcc reads
# a comma in a -D value as a separator.
FA_TYPES = [
    "q4_0",
    "q4_1",
    "q5_0",
    "q5_1",
    "q8_0",
    "bf16",
    "f16",
    "f8_e4m3",
]

FA_QUANTS = [
    "q4_0-q4_0",
    "q8_0-q8_0",
    "f16-f16",
    "bf16-bf16",
    "f8_e4m3-f8_e4m3",
]

FA_DEFINES = [
    "GGML_CUDA_FA_%s_%s=%d" % (k.upper(), v.upper(), int(k + "-" + v in FA_QUANTS))
    for k in FA_TYPES
    for v in FA_TYPES
]

GGML_CUDA_SRCS = glob(
    [
        "ggml/src/ggml-cuda/*.cu",
        "ggml/src/ggml-cuda/template-instances/fattn-tile*.cu",
        "ggml/src/ggml-cuda/template-instances/fattn-mma*.cu",
        "ggml/src/ggml-cuda/template-instances/mmq*.cu",
        "ggml/src/ggml-cuda/template-instances/mmf*.cu",
    ],
) + [
    "ggml/src/ggml-cuda/template-instances/fattn-vec-instance-%s.cu" % pair
    for pair in FA_QUANTS
]

cuda_library(
    name = "ggml_cuda_objs",
    srcs = GGML_CUDA_SRCS,
    hdrs = glob([
        "ggml/src/ggml-cuda/**/*.cuh",
        "ggml/src/ggml-cuda/vendors/*.h",
        "ggml/src/*.h",
        "ggml/include/*.h",
    ]),
    # The GPUs Modal rents: T4 (7.5), A100 (8.0), A10G (8.6), L4 and L40S
    # (8.9), H100 and H200 (9.0); 9.0's PTX too, which a newer GPU (B200)
    # compiles when it loads the module.
    archs = [
        "compute_75:sm_75",
        "compute_80:sm_80,sm_86,sm_89",
        "compute_90:compute_90,sm_90",
    ],
    copts = [
        "-use_fast_math",
        "-extended-lambda",
        "-compress-mode=size",
    ],
    host_copts = [
        "-O3",
        "-fPIC",
        "-w",
    ],
    includes = [
        "ggml/include",
        "ggml/src",
        "ggml/src/ggml-cuda",
    ],
    local_defines = [
        "NDEBUG",
        "GGML_BACKEND_DL",
        "GGML_BACKEND_BUILD",
        "GGML_BACKEND_SHARED",
        "GGML_SHARED",
        "GGML_CUDA_PEER_MAX_BATCH_SIZE=128",
        "GGML_CUDA_USE_GRAPHS",
    ] + FA_DEFINES,
    target_compatible_with = LINUX_X86_64,
    alwayslink = True,
    # cuBLAS is linked as the host's libcublas.so.12: static, it was most of
    # a 939 MB module. Anyone running CUDA has the toolkit's libraries.
    deps = [
        "@cuda//:cublas",
        "@cuda//:cuda",
    ],
)

# The cuBLAS libraries the module links, as files, for the `-cuda` image
# (scripts/release/stage_cuda.sh).
shared_libraries(
    name = "cublas_libs",
    target_compatible_with = LINUX_X86_64,
    visibility = ["//visibility:public"],
    deps = ["@cuda//:cublas"],
)

# NVIDIA's license for the CUDA runtime the module links in and for
# cuBLAS, verbatim from the archive each was fetched from, to ship beside
# them (scripts/release/stage_cuda.sh).
genrule(
    name = "nvidia_licenses",
    srcs = [
        "@cuda_cudart_linux_x86_64_12_9_1//:cudart/LICENSE",
        "@cuda_cublas_linux_x86_64_12_9_1//:cublas/LICENSE",
    ],
    outs = [
        "nvidia/cudart/LICENSE",
        "nvidia/cublas/LICENSE",
    ],
    cmd = " && ".join([
        "cp $(location @cuda_cudart_linux_x86_64_12_9_1//:cudart/LICENSE) $(location nvidia/cudart/LICENSE)",
        "cp $(location @cuda_cublas_linux_x86_64_12_9_1//:cublas/LICENSE) $(location nvidia/cublas/LICENSE)",
    ]),
    target_compatible_with = LINUX_X86_64,
    visibility = ["//visibility:public"],
)

cc_shared_library(
    name = "ggml_cuda_so",
    shared_lib_name = "libggml-cuda.so",
    target_compatible_with = LINUX_X86_64,
    visibility = ["//visibility:public"],
    deps = [":ggml_cuda_objs"],
)

exports_files([
    "LICENSE",
    "ggml/src/ggml-cpu/llamafile/sgemm.cpp",
    "vendor/hash/rotate-bits/LICENSE.md",
    "vendor/hash/xxhash/LICENSE",
])
