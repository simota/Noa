import pathlib, runpy, sys
sys.argv += ["docs/設計メモ.md", "src/core.txt"]
runpy.run_path(str(pathlib.Path(__file__).parents[1] / "dgrade.py"), run_name="__main__")
