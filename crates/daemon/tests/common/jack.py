#!/usr/bin/python3
"""The stand-in for Jack beside this file, with one more step for its script:

  {"wait": "go"}          nothing, until there is a file with this name beside this program

So a test decides when a turn goes on, and no turn depends on how fast the machine is.
"""

import os
import runpy
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sleep = time.sleep


def wait(how_long):
    if not isinstance(how_long, str):
        return sleep(how_long)
    # Without the folder the test is over.
    while os.path.isdir(HERE) and not os.path.exists(os.path.join(HERE, how_long)):
        sleep(0.01)


time.sleep = wait
runpy.run_path(os.path.join(HERE, "stand_in.py"), run_name="__main__")
