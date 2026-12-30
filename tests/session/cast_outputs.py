"""Monitor consent on two independent outputs of the offline cast guest."""

import tomllib

from dual import confirmed, connectors, start as start_login
from lock import inventory, wait_for
from navigation import identity


def profile(settings, connector):
    first, second = connectors()
    outputs = tomllib.loads(settings)["outputs"]
    assert connector == first and list(outputs) == [first] and outputs[first]["mode"] == "sdr"
    timing = 'scale = 1\ntiming = { width = 1280, height = 720, refresh_mhz = 60000 }\n'
    return f'{settings}\n{timing}[outputs."{second}"]\nmode = "sdr"\n{timing}'


def rules():
    first, second = connectors()
    return f'''
[[desktop.rules]]
app_id = "cast-public"
output = "{first}"
[[desktop.rules]]
app_id = "cast-peer"
output = "{second}"
'''


def _view(names, dialog=False):
    heads = confirmed(dict.fromkeys(names, 1))
    if not heads:
        return None
    event = inventory()
    state = event["state"]
    outputs = state["outputs"]
    if len(outputs) != 2 or outputs[0]["key"] == outputs[1]["key"]:
        return None

    terminals = {}
    windows = set()
    focus = None
    for output in outputs:
        name = output["connector"]
        view = output["displayed"]
        if name not in heads or not view or view["overview"]:
            return None
        # KMS generations and desktop output keys are independent. Join the
        # two reports by connector and confirmed workspace, retain both IDs.
        head = heads[name]
        workspace = identity(view["workspace"])
        if workspace != identity(head["workspace"]):
            return None
        for space in output["workspaces"]:
            for p in space["placements"]:
                if space["key"] != view["workspace"] or not (p["displayed"] and p["controller"]):
                    return None
                window = identity(p["window"])
                windows.add(window)
                if p["focused"]:
                    if focus or state["keyboard"] != output["key"]:
                        return None
                    focus = window
                if p.get("always_on_top"):
                    if not dialog or not p["focused"]:
                        return None
                elif name in terminals:
                    return None
                else:
                    terminals[name] = head["generation"], identity(output["key"]), workspace, window
    if focus and terminals.keys() == heads.keys() and len(windows) == 2 + dialog:
        return (event["epoch"], terminals), focus


def start():
    names = connectors()
    start_login(names[0])
    pair, _ = wait_for(lambda: _view(names))
    return pair


def shown(pair, dialog=False):
    _, terminals = pair
    view = _view(terminals, dialog)
    if view and view[0] == pair:
        return view[1]
