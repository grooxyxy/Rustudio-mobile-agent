import sys
import zipfile

LIB_NAME = "librustudio_android.so"
KEEP_STORED = (".so", ".arsc", ".dex")


def is_signature(name):
    return name.startswith("META-INF/") and (
        name.endswith((".SF", ".RSA", ".DSA", ".EC")) or name == "META-INF/MANIFEST.MF"
    )


def main(argv):
    if len(argv) < 4:
        print("usage: add_abi_libs.py IN.apk OUT.apk ABI=path/to/librustudio_android.so ...", file=sys.stderr)
        return 2
    src, dst = argv[1], argv[2]
    extra = {}
    for item in argv[3:]:
        abi, _, path = item.partition("=")
        if not abi or not path:
            print(f"bad argument {item!r}", file=sys.stderr)
            return 2
        extra[f"lib/{abi}/{LIB_NAME}"] = path
    with zipfile.ZipFile(src, "r") as zin, zipfile.ZipFile(dst, "w") as zout:
        for info in zin.infolist():
            name = info.filename
            if is_signature(name) or name in extra:
                continue
            zi = zipfile.ZipInfo(name, date_time=info.date_time)
            zi.compress_type = zipfile.ZIP_STORED if name.endswith(KEEP_STORED) else zipfile.ZIP_DEFLATED
            zi.external_attr = info.external_attr
            zout.writestr(zi, zin.read(name))
        for name, path in sorted(extra.items()):
            zi = zipfile.ZipInfo(name)
            zi.compress_type = zipfile.ZIP_STORED
            with open(path, "rb") as f:
                zout.writestr(zi, f.read())
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
