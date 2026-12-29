"""Checks for the private Bionic staging tool; run with python3 -B tools/test_aurora_bionic.py."""
import hashlib
from pathlib import Path
import runpy
import tempfile
import unittest


stage = runpy.run_path(str(Path(__file__).with_name("stage-aurora-bionic.py")))


class PortableBionic(unittest.TestCase):
    def test_checked_input(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            original = root / "input"
            original.write_bytes(b"fixture")
            sha = hashlib.sha256(b"fixture").hexdigest()
            read = stage["read_checked"]
            self.assertEqual(read(root, "input", sha), b"fixture")
            (root / "alias").symlink_to(original)
            with self.assertRaises(ValueError):
                read(root, "alias", sha)
            with self.assertRaises(ValueError):
                read(root, "input", "0" * 64)
            self.assertEqual(original.read_bytes(), b"fixture")

    def test_only_pinned_build_facts_are_published(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            data = ("ro.build.version.sdk=37\nro.build.id=TEST\nro.build.date.utc=123\n"
                    "ro.system.product.cpu.abilist=arm64-v8a,armeabi-v7a\n"
                    "ro.system.product.cpu.abilist64=arm64-v8a\n"
                    "ro.system.product.cpu.abilist32=armeabi-v7a\n"
                    "ro.product.cpu.abi=arm64-v8a\nro.serialno=private\n"
                    "ro.build.fingerprint=private\nro.product.first_api_level=29\n"
                    "ro.dalvik.vm.native.bridge.extra=private\n").encode()
            (root / "build.prop").write_bytes(data)
            from unittest.mock import patch
            props = stage["properties"]
            with patch.dict(props.__globals__, BUILD_PROP=hashlib.sha256(data).hexdigest()):
                values = dict(line.split("=", 1) for line in props(root).splitlines())
                self.assertEqual(values["ro.build.id"], "TEST")
                self.assertEqual(values["ro.build.date.utc"], "123")
                self.assertEqual(values["ro.product.cpu.abi"], "arm64-v8a")
                self.assertEqual(values["ro.product.cpu.abilist32"], "armeabi-v7a")
                self.assertNotIn("private", values.values())
                self.assertNotIn("ro.product.first_api_level", values)
                (root / "build.prop").write_bytes(data + b"\n")
                with self.assertRaises(ValueError):
                    props(root)

    def test_no_partial_rewrite_on_layout_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("ld-android.so", "libc.so"):
                path = Path(tmp) / name
                original = b"/dev/__properties__\0" * 3
                path.write_bytes(original)
                with self.assertRaises(ValueError):
                    stage["private_paths"](path, "arm64")
                self.assertEqual(path.read_bytes(), original)

    def test_public_libraries_respect_platform_and_abi(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for arch in ("arm", "arm64"):
                (root / arch).mkdir()
                (root / arch / "libandroid.so").touch()
                (root / arch / "private.so").touch()
            (root / "arm64/libwide.so").touch()
            manifest = "# GSI\nlibandroid.so\nlibwide.so 64 nopreload\nmissing.so\n"
            public = stage["public_libraries"]
            self.assertEqual(public(manifest, root, ["arm"]), ["libandroid.so"])
            self.assertEqual(public(manifest, root, ["arm", "arm64"]),
                             ["libandroid.so", "libwide.so 64 nopreload"])

    def test_framework_inputs_and_boot_class_path(self):
        runtime = stage["ROOT"] / "tools/aurora-bionic"
        framework = runtime / "framework-api37.sha256"
        inputs = {}
        for file in [runtime / "art-api37.sha256", framework]:
            for line in file.read_text().splitlines():
                sha, path = line.split()
                self.assertRegex(sha, r"^[0-9a-f]{64}$")
                self.assertNotIn(path, inputs)
                self.assertFalse(Path(path).is_absolute())
                self.assertNotIn("..", Path(path).parts)
                inputs[path] = sha
        jars = (runtime / "framework-api37.bcp").read_text().splitlines()
        self.assertEqual(len(jars), len(set(Path(j).name for j in jars)))
        self.assertEqual(jars[0], "/apex/com.android.art/javalib/core-oj.jar")
        self.assertEqual(jars[5], "/system/framework/framework.jar")
        self.assertEqual(jars[13], "/apex/com.android.i18n/javalib/core-icu4j.jar")
        for jar in jars:
            self.assertIn(jar.removeprefix("/system").lstrip("/"), inputs)
        self.assertIn("framework/framework-res.apk", inputs)
        for bits, lib in [("32", "lib"), ("64", "lib64")]:
            self.assertIn("bin/app_process" + bits, inputs)
            for name in ["libbinder", "libandroid_runtime", "libhwui", "libandroidfw",
                         "libjnigraphics", "libOpenSLES"]:
                self.assertIn(f"{lib}/{name}.so", inputs)

    def test_both_abis_and_consistent_core_runtime(self):
        root = stage["ROOT"]
        manifest = root / "tools/aurora-bionic/art-api37.sha256"
        files = {path: digest for digest, path in
                 (line.split() for line in manifest.read_text().splitlines())}
        self.assertEqual(len(files), len(manifest.read_text().splitlines()))
        pins = {path: digest for digest, path in
                (line.split() for line in stage["PINS"].read_text().splitlines())}
        common = set(files) & set(pins)
        self.assertEqual(len(common), 4)  # libart and dalvikvm for each ABI
        for path in common:
            self.assertEqual(pins[path], files[path])
        for path in files:
            if "/lib/" in path:
                self.assertIn(path.replace("/lib/", "/lib64/"), files)
            if "/lib64/" in path:
                self.assertIn(path.replace("/lib64/", "/lib/"), files)


if __name__ == "__main__":
    unittest.main()
