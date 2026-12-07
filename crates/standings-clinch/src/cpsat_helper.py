"""The standings engine's CP-SAT helper. It keeps the models it is sent and solves them on request.

Started by the engine as `python -c <this file> <OR-tools version the engine was tested with>`. The first line it
writes is `ok <version>`, or `bad <reason>` and it stops. After that it reads requests on stdin:

  A <model> <bytes>\\n<text>         add to the model: `variables{..}` and `constraints{..}` in protobuf text format
  B <model> <col> <lo> <hi> ...     replace the domains of columns
  S <model> <presolve 0|1> <deterministic time|-> <seconds|-> <col> <value> ...
                                    solve; the pairs are hints. Answer: `<status> <deterministic time> <n> <values>`
                                    with status 0 (limit reached), 2 or 4 (a solution follows) or 3 (infeasible)
  D <model>                         forget the model

Anything it cannot do is answered with `E <reason>`, and it stops. It also stops when stdin closes.
"""
import sys


def main():
    out = sys.stdout.buffer
    inp = sys.stdin.buffer

    def say(text):
        out.write(text.encode("utf-8", "replace") + b"\n")
        out.flush()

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
            line = inp.readline()
            if not line:
                return
            f = line.split()
            op = f[0]
            if op == b"S":
                m = model(f[1])
                params = cmh.SatParameters()
                params.num_workers = 1
                params.random_seed = 1
                params.linearization_level = 2
                params.cp_model_presolve = f[2] == b"1"
                if f[3] != b"-":
                    params.max_deterministic_time = float(f[3])
                if f[4] != b"-":
                    params.max_time_in_seconds = float(f[4])
                m.clear_solution_hint()
                if len(f) > 5:
                    m.solution_hint.vars.extend(map(int, f[5::2]))
                    m.solution_hint.values.extend(map(int, f[6::2]))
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
                text = inp.read(int(f[2])).decode()
                if not model(f[1]).merge_text_format(text):
                    raise ValueError("the model text does not parse")
            elif op == b"D":
                models.pop(f[1], None)
            else:
                raise ValueError("unknown request %r" % (op,))
    except Exception as error:
        say("E %r" % (error,))


main()
