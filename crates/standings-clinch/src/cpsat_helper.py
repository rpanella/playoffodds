"""The standings engine's CP-SAT helper. It keeps the models it is sent and solves them on request.

Started by the engine as `python -c <this file> <OR-tools version the engine was tested with>`. The first line it
writes is `ok <version>`, or `bad <reason>` and it stops. After that it reads requests on stdin:

  A <model> <bytes>\\n<text>         add to the model: `variables{..}` and `constraints{..}` in protobuf text format
  B <model> <col> <lo> <hi> ...     replace the domains of columns
  S <model> <presolve 0|1> <deterministic time|-> <seconds|->
                                    solve. Answer: `<status> <deterministic time> <n> <values>`
                                    with status 0 (limit reached), 2 or 4 (a solution follows) or 3 (infeasible)
  D <model>                         forget the model

Anything it cannot do is answered with `E <reason>`, and it stops.

It also stops when stdin ends, at once, whatever it is doing: the requests are read by a thread of their own (`read`),
which ends the process when the stream does. That is how the engine stops a helper, and it is what happens when the
engine is gone, since the engine alone holds the other end. A solve does not look at stdin, so a helper that read its
requests between solves would go on to the end of the solve it is in, for an engine that no longer wants the answer or
is no longer there; and whatever stands between the engine and this process (a launcher, a wrapper) may be stopped by
the engine without this process being stopped with it.
"""
import os
import queue
import sys
import threading


def main():
    out = sys.stdout.buffer
    requests = queue.Queue()

    def say(text):
        out.write(text.encode("utf-8", "replace") + b"\n")
        out.flush()

    def read():
        inp = sys.stdin.buffer
        try:
            while True:
                line = inp.readline()
                if not line:
                    break
                f = line.split()
                text = None
                if f and f[0] == b"A":
                    text = inp.read(int(f[2]))
                    if len(text) < int(f[2]):
                        break
                requests.put((f, text))
        except Exception as error:
            requests.put(error)
            return
        os._exit(0)

    # Before anything that takes time: the engine may be gone while OR-tools is still loading.
    threading.Thread(target=read, daemon=True).start()

    try:
        import ortools
        from ortools.sat.python import cp_model_helper as cmh
    except Exception as error:
        say("bad %r" % (error,))
        return
    if ortools.__version__ != sys.argv[1]:
        say("bad OR-tools %s, the engine needs %s" % (ortools.__version__, sys.argv[1]))
        return
    say("ok %s" % ortools.__version__)

    models = {}

    def model(key):
        found = models.get(key)
        if found is None:
            found = models[key] = cmh.CpModelProto()
        return found

    try:
        while True:
            request = requests.get()
            if isinstance(request, Exception):
                raise request
            f, text = request
            op = f[0]
            if op == b"S":
                m = model(f[1])
                params = cmh.SatParameters()
                params.num_workers = 1
                params.random_seed = 1
                params.linearization_level = 2
                presolve = f[2] == b"1"
                params.cp_model_presolve = presolve
                if presolve:
                    # At most two rounds of presolve, where CP-SAT's default is at most three. Measured on eighteen
                    # long lists against one round, a list took 1.015 of its time with two and 1.108 with three
                    # (geometric means). One is too few: the playoff clinch list of DAL 2022 wk 15 did not finish
                    # in 30 minutes with one round, and takes 70 to 75 s with two and about 50 s with three.
                    params.max_presolve_iterations = 2
                if f[3] != b"-":
                    params.max_deterministic_time = float(f[3])
                if f[4] != b"-":
                    params.max_time_in_seconds = float(f[4])
                solver = cmh.SolveWrapper()
                solver.set_parameters(params)
                response = solver.solve(m)
                status = int(response.status)
                if status == 1:
                    raise ValueError("CP-SAT calls the model invalid: " + response.solution_info)
                values = response.solution if status in (2, 4) else ()
                say("%d %r %d %s" % (status, response.deterministic_time, len(values), " ".join(map(str, values))))
            elif op == b"B":
                variables = model(f[1]).variables
                for i in range(2, len(f), 3):
                    domain = variables[int(f[i])].domain
                    domain.clear()
                    domain.extend((int(f[i + 1]), int(f[i + 2])))
            elif op == b"A":
                if not model(f[1]).merge_text_format(text.decode()):
                    raise ValueError("the model text does not parse")
            elif op == b"D":
                models.pop(f[1], None)
            else:
                raise ValueError("unknown request %r" % (op,))
    except Exception as error:
        say("E %r" % (error,))


main()
# Not by returning: the thread that reads stdin is in the middle of a read, and Python does not end in good order
# around a thread like that.
sys.stdout.flush()
os._exit(0)
