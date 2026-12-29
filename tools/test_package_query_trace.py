"""Synthetic API-37 Binder logs; no APK, phone or raw trace is required."""
import io
from pathlib import Path
import runpy
import struct
import unittest


report = runpy.run_path(str(Path(__file__).parent / "diagnostics/package-query-trace.py"))["report"]


def string16(text):
    encoded = text.encode("utf-16le")
    value = struct.pack("<i", len(encoded) // 2) + encoded + b"\0\0"
    return value + bytes(-len(value) % 4)


def sample(code=3, flags=0x40, package="org.example", user=0, header=True):
    data = struct.pack("<Ii4s", 0, -1, b"TSYS") if header else b""
    data += string16("android.content.pm.IPackageManager")
    data += string16(package) + struct.pack("<Qi", flags, user)
    reply = f'PackageInfo Some("{package}")' if code == 3 else "ApplicationInfo"
    return (f"[+100 ms] [binder]   cmd=0x40406300 target=4 code={code} flags=0x12 data={len(data)} offsets=0\n"
            f"[+100 ms] [binder]   parcel: {data.hex(' ')}\n"
            f"[+100 ms] [binder]   dispatch target=4 (package) code={code}\n"
            f"[+101 ms] [binder]   -> {reply} (512 bytes)\n")


class PackageQueryTraceTest(unittest.TestCase):
    def test_flag_width_alignment_and_redaction(self):
        trace = (sample(flags=0x10000000) + sample(flags=0x40, header=False)
                 + sample(9, 0x80) + sample(flags=0x2008000000, package="org.second")
                 + sample(user=10))
        rows = list(report(io.StringIO(trace)))
        self.assertEqual(len(rows), 5)
        self.assertEqual(rows[0], "getPackageInfo target=1 flags=0x10000000 known=MATCH_DIRECT_BOOT_AUTO metadata_bytes=512")
        self.assertIn("target=1 flags=0x40 known=GET_SIGNATURES", rows[1])
        self.assertIn("getApplicationInfo target=1 flags=0x80 known=GET_META_DATA", rows[2])
        self.assertIn("target=2 flags=0x2008000000 known=GET_SIGNING_CERTIFICATES", rows[3])
        self.assertIn("target=3 ", rows[4])
        self.assertNotIn("org.", str(rows))

    def test_never_attribute_partial_or_interleaved_parcels(self):
        good = sample()
        for bad in [
            good.replace("parcel: ", "parcel: ff "),
            good.replace("parcel: ", "parcel: xx "),
            good.replace("dispatch target=4", "dispatch target=5"),
            good.replace("-> PackageInfo", "-> ApplicationInfo"),
            good.replace("dispatch target", "raw: interleaved\n[binder] dispatch target"),
            good.replace("61 00 6e 00", "62 00 6e 00", 1),
            good.replace("data=128", "data=401"),
        ]:
            with self.subTest(bad=bad[:65]):
                self.assertEqual(list(report(io.StringIO(bad + good))), list(report(io.StringIO(good))))


if __name__ == "__main__":
    unittest.main()
