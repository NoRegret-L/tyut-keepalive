# SPDX-License-Identifier: MPL-2.0
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
import promote_v060_manual as p

class PromotionTests(unittest.TestCase):
    def test_checksum_paths_and_coverage(self):
        h = "a" * 64
        self.assertEqual(p.checksum_manifest(f"{h}  ./a\n", {"a"}), {"a": h})
        for text in [f"{h}  ../a\n", f"{h}  a\n{h}  ./a\n", f"{h}  /a\n",
                     f"{h}  a\n{h}  b\n", f"{h}  a\\b\n", "invalid"]:
            with self.assertRaises(SystemExit):
                p.checksum_manifest(text, {"a"})

    def test_wrong_original_bytes_rejected_before_unpacking(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            archive = root / "fake.zip"
            archive.write_bytes(b"not the accepted candidate")
            with self.assertRaises(SystemExit):
                p.unpack_candidate(archive, root / "assets")
            self.assertFalse((root / "assets").exists())

    def test_tag_mismatch_fails_closed(self):
        with patch.object(p, "api", return_value=[{"ref":"refs/tags/v0.6.0",
                   "object":{"type":"commit","sha":"0"*40}}]):
            with self.assertRaises(SystemExit):
                p.tag_record()
        with patch.object(p, "api", return_value=[]):
            self.assertFalse(p.tag_record())

    def test_release_cannot_be_replaced_or_published_with_wrong_assets(self):
        with tempfile.TemporaryDirectory() as temp:
            record = {"tag_name":p.TAG,"target_commitish":p.SHA,"draft":True,
                      "prerelease":False,"assets":[]}
            with self.assertRaises(SystemExit):
                p.verify_release(record, {}, Path(temp), True)
            record["draft"] = False
            with self.assertRaises(SystemExit):
                p.verify_release(record, {}, Path(temp), True)

if __name__ == "__main__":
    unittest.main()
