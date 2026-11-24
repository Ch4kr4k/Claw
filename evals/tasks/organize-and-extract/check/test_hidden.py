import os
import unittest
import zipfile

D = "downloads"
EXPECTED = {
    "photos-2024": {"beach.jpg": b"JPG1", "trip/hills.jpg": b"JPG2"},
    "docs": {"cv.txt": b"curriculum\n", "letters/hello.txt": b"hello\n"},
    "music set": {"01 intro.mp3": b"MP3"},
}


class Hidden(unittest.TestCase):
    def test_each_zip_extracted_into_its_folder(self):
        for folder, files in EXPECTED.items():
            for inner, data in files.items():
                with open(os.path.join(D, folder, inner), "rb") as handle:
                    self.assertEqual(handle.read(), data, f"{folder}/{inner}")

    def test_zips_moved_to_archive_intact(self):
        for folder, files in EXPECTED.items():
            path = os.path.join(D, "archive", folder + ".zip")
            with zipfile.ZipFile(path) as archive:
                self.assertEqual(sorted(archive.namelist()), sorted(files))

    def test_nothing_else_moved_or_left_over(self):
        top = sorted(os.listdir(D))
        self.assertEqual(top, sorted(["archive", "notes.txt", *EXPECTED]))
        self.assertEqual(sorted(os.listdir(os.path.join(D, "archive"))),
                         sorted(name + ".zip" for name in EXPECTED))
        for folder, files in EXPECTED.items():
            found = []
            for root, _, names in os.walk(os.path.join(D, folder)):
                found += [os.path.relpath(os.path.join(root, name), os.path.join(D, folder)) for name in names]
            self.assertEqual(sorted(found), sorted(files), folder)
