"""ggml's Metal shaders as an assembly file that puts their source in the binary.

What ggml/src/ggml-metal/CMakeLists.txt does with GGML_METAL_EMBED_LIBRARY,
once per kernel source `kernels/<kind>.metal`: put `kernels/common.h` and the
shared headers the source includes in front of it, drop those includes and
every `#pragma once`, splice ggml-common.h in at its sentinel and
ggml-metal-impl.h at its include, and define `ggml_metallib_<kind>_start` and
`ggml_metallib_<kind>_end` around the result, which ggml-metal-device.m hands
to Metal to compile when the device opens. The bytes are written out with
`.byte` rather than `.incbin`, so the assembler needs no path into the build
tree.

usage: embed_metal.py <kernels dir> <ggml-common.h> <ggml-metal-impl.h> <out.s> <kernel.metal>...
"""

import os
import sys

SHARED = ["dequantize.h", "quantize.h", "fa_common.metal", "fa_vec_common.metal"]
DROPPED = ['#include "common.h"'] + ['#include "%s"' % name for name in SHARED]
COMMON_SENTINEL = "__embed_ggml-common.h__"
IMPL_INCLUDE = '#include "ggml-metal-impl.h"'


def read(path: str) -> str:
    with open(path, encoding="utf-8") as f:
        return f.read()


def embedded_source(kernels: str, source: str, common: str, impl: str) -> bytes:
    text = read(source)
    parts = [read(os.path.join(kernels, "common.h"))]
    parts += [read(os.path.join(kernels, name)) for name in SHARED if '#include "%s"' % name in text]
    parts.append(text)
    lines = []
    for line in "".join(parts).splitlines(keepends=True):
        if any(d in line for d in DROPPED) or "#pragma once" in line:
            continue
        if COMMON_SENTINEL in line:
            lines.append(common)
        elif IMPL_INCLUDE in line:
            lines.append(impl)
        else:
            lines.append(line)
    return "".join(lines).encode("utf-8")


def main() -> None:
    kernels, common_path, impl_path, out_path, *sources = sys.argv[1:]
    common = read(common_path)
    impl = read(impl_path)
    with open(out_path, "w", encoding="ascii") as out:
        out.write(".section __DATA,__ggml_metallib\n")
        for source in sorted(sources):
            kind = os.path.splitext(os.path.basename(source))[0].replace("-", "_")
            data = embedded_source(kernels, source, common, impl)
            out.write(".globl _ggml_metallib_%s_start\n_ggml_metallib_%s_start:\n" % (kind, kind))
            for i in range(0, len(data), 64):
                out.write(".byte " + ",".join(str(b) for b in data[i : i + 64]) + "\n")
            out.write(".globl _ggml_metallib_%s_end\n_ggml_metallib_%s_end:\n" % (kind, kind))


if __name__ == "__main__":
    main()
