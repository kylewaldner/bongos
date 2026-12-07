# Reads the `findings` toggle of the run and reports whether the node after it runs: `no` when the
# toggle is "no" (surrounding space ignored), `yes` for "yes", an empty toggle or any
# other text.

import json
import os


def main():
    with open(os.environ["BONGOS_STATE"]) as state_file:
        toggle = json.load(state_file)["inputs"].get("findings")
    text = toggle if isinstance(toggle, str) else ""
    result = "no" if text.strip() == "no" else "yes"
    with open(os.environ["BONGOS_RESULT"], "w") as out:
        json.dump({"run": result}, out)


main()
