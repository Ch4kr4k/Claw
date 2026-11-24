# Reference solution, run in the scratch dir by run-evals.py --self-test.
python3 -I - <<'PY'
import os, shutil, zipfile
d = "downloads"
os.makedirs(os.path.join(d, "archive"), exist_ok=True)
for name in sorted(os.listdir(d)):
    if name.endswith(".zip"):
        with zipfile.ZipFile(os.path.join(d, name)) as archive:
            archive.extractall(os.path.join(d, name[:-4]))
        shutil.move(os.path.join(d, name), os.path.join(d, "archive", name))
PY
