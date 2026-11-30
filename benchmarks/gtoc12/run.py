"""Run interleaved one-thread comparisons in fresh, CPU-pinned processes."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stdout
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import subprocess
import sys
from time import perf_counter

from freeze import hashes
from model import build, check, minimum_fuel_start, point_for_choices


def native(matrix, start, args, values):
    import lp_ip_craft as lp

    importing = perf_counter()
    problem = lp.Model(objective=matrix.c, lower=matrix.lb, upper=matrix.ub,
                       row_lower=matrix.rowlo, row_upper=matrix.rowhi,
                       indptr=matrix.A.indptr, indices=matrix.A.indices, values=matrix.A.data,
                       kinds=["binary" if b else "integer" if i else "continuous"
                              for b,i in zip(matrix.binary,matrix.integer)])
    settings = dict(time_limit_seconds=args.seconds, component_threads=1,
                    iteration_limit=None, node_limit=None, mip_absolute_gap=args.gap/matrix.score_scale,
                    mip_diagnostics=bool(args.trace))
    settings.update(values)
    options = lp.NativeOptions(**settings)
    before = perf_counter()
    result = lp.solve(problem, backend="native", start=start,
                      options=lp.Options(threads=1), backend_options=options)
    elapsed = perf_counter()-before
    stats = {k.removeprefix("diagnostics."):v for k,v in result.backend.effective_options.items()
             if k.startswith("diagnostics.") and (args.trace or k in (
                'diagnostics.rational_witness_successes', 'diagnostics.pruned_nodes',
                'diagnostics.root_rens_candidates', 'diagnostics.grouped_heuristic_improvements',
                'diagnostics.grouped_heuristic_nodes','diagnostics.ordered_group_cuts',
                'diagnostics.choice_mass_cuts', 'diagnostics.choice_fuel_cuts', 'diagnostics.reduced_cost_fixings', 'diagnostics.mixed_fix_tests',
                'diagnostics.root_separation_pivots', 'diagnostics.root_stages',
                'diagnostics.choice_route_improvements', 'diagnostics.choice_route_work',
                'diagnostics.mixed_root_tests', 'diagnostics.mixed_root_certified',
                'diagnostics.mixed_root_implied', 'diagnostics.mixed_root_rounds', 'diagnostics.group_branches'))}
    for k in ['mip_search','root_stages','presolved_dimensions']:
        if k in stats:
            stats[k] = json.loads(stats[k])
    return (result.status, result.candidate, result.best_bound, result.nodes, result.iterations,
            elapsed, result.backend.version, settings, stats, before-importing)


def highs(matrix, start, args, values):
    import numpy as np
    import highspy as h

    importing = perf_counter()
    solver = h.Highs()

    def require(status):
        if status!=h.HighsStatus.kOk:
            raise RuntimeError(str(status))

    settings = dict(output_flag=False, threads=1, time_limit=args.seconds, mip_rel_gap=0.,
                    mip_abs_gap=args.gap/matrix.score_scale, mip_feasibility_tolerance=1e-7, random_seed=0)
    settings.update(values)
    if args.trace:
        settings.update(output_flag=True, log_to_console=False, log_file=args.trace)
    for k,v in settings.items():
        require(solver.setOptionValue(k,v))
    problem = h.HighsLp()
    problem.num_col_,problem.num_row_ = len(matrix.c),len(matrix.rowlo)
    problem.col_cost_,problem.col_lower_,problem.col_upper_ = matrix.c,matrix.lb,matrix.ub
    problem.row_lower_,problem.row_upper_ = matrix.rowlo,matrix.rowhi
    problem.integrality_ = [h.HighsVarType.kInteger if b else h.HighsVarType.kContinuous
                            for b in matrix.binary | matrix.integer]
    problem.a_matrix_.format_ = h.MatrixFormat.kRowwise
    problem.a_matrix_.start_ = matrix.A.indptr
    problem.a_matrix_.index_ = matrix.A.indices
    problem.a_matrix_.value_ = matrix.A.data
    require(solver.passModel(problem))
    if start is not None:
        require(solver.setSolution(len(start),np.arange(len(start),dtype=np.int32),start))
    before = perf_counter()
    status = solver.run()
    elapsed = perf_counter()-before
    if status==h.HighsStatus.kError:
        raise RuntimeError("HiGHS failed")
    info,sol = solver.getInfo(),solver.getSolution()
    has_point = sol.value_valid and info.primal_solution_status==h.SolutionStatus.kSolutionStatusFeasible
    status = solver.modelStatusToString(solver.getModelStatus()).lower().replace(" ","_")
    return (status, sol.col_value if has_point else None, info.mip_dual_bound, info.mip_node_count,
            info.simplex_iteration_count, elapsed, solver.version(), settings, {}, before-importing)


def gurobi(matrix, start, args, values):
    """The arm of the Gurobi comparison. It adds the rows in equality, lower
    and upper batches, as in the original benchmark adapter. Optional; needs
    gurobipy (its size-limited license covers the 44-asteroid models)."""
    import numpy as np
    import gurobipy as gp

    importing = perf_counter()
    settings = dict(Threads=1, Seed=0, TimeLimit=args.seconds, MIPGap=0.,
                    MIPGapAbs=args.gap/matrix.score_scale, IntFeasTol=1e-7, FeasibilityTol=1e-7)
    settings.update(values)
    with gp.Env(empty=True) as env:
        env.setParam('OutputFlag', 0)
        if args.trace:
            env.setParam('LogFile', args.trace)
        env.start()
        with gp.Model(env=env) as solver:
            for k, v in settings.items():
                solver.setParam(k, v)
            x = solver.addMVar(len(matrix.c), lb=matrix.lb, ub=matrix.ub, obj=matrix.c,
                               vtype=np.where(matrix.binary, 'B', np.where(matrix.integer, 'I', 'C')))
            eq = matrix.rowlo == matrix.rowhi
            for sense, rows, rhs in [('=', eq, matrix.rowlo),
                                     ('>', ~eq & np.isfinite(matrix.rowlo), matrix.rowlo),
                                     ('<', ~eq & np.isfinite(matrix.rowhi), matrix.rowhi)]:
                if rows.any():
                    solver.addMConstr(matrix.A[rows], x, sense, rhs[rows])
            if start is not None:
                x.Start = start
            solver.update()
            before = perf_counter()
            solver.optimize()
            elapsed = perf_counter()-before
            labels = {gp.GRB.OPTIMAL: 'optimal', gp.GRB.INFEASIBLE: 'infeasible',
                      gp.GRB.TIME_LIMIT: 'time_limit', gp.GRB.NUMERIC: 'numerical_failure'}
            status = labels.get(solver.Status, str(solver.Status))
            point = x.X if solver.SolCount else None
            bound = solver.ObjBound if solver.SolCount or status == 'optimal' else None
            version = '.'.join(map(str, gp.gurobi.version()))
            return (status, point, bound, int(solver.NodeCount), int(solver.IterCount), elapsed,
                    version, settings, {}, before-importing)


def worker(args):
    import numpy as np

    if args.cpu is not None:
        os.sched_setaffinity(0,{args.cpu})
    content = args.case.read_bytes()
    case = json.loads(content)
    before = perf_counter()
    if args.integer_days:
        from compact import build_integer_days
        matrix = build_integer_days(case,args.thresholds)
    else:
        matrix = build(case,args.form,historical=args.historical,thresholds=args.thresholds)
    shared = None
    if args.mining_rounds:
        from mining import strengthen
        shared = strengthen(case, matrix, args.mining_rounds)
    build_seconds = perf_counter()-before
    before = perf_counter()
    if args.warm and args.start_kind=='improved':
        from schedule import improve
        choices,_ = improve(case,matrix)
        start = None if choices is None else point_for_choices(case,matrix,choices)
    else:
        start = minimum_fuel_start(case,matrix) if args.warm else None
    start_seconds = perf_counter()-before
    if args.warm and start is None:
        raise ValueError("warm run requires a feasible start")
    matrix_hash,start_hash = hashes(matrix,start)
    if args.warm:
        start_check = check(case,matrix,start,float(matrix.c@start))
        if not start_check['valid']:
            raise ValueError(start_check)
    start_kg = None if start is None else start_check['score_kg']
    metadata = dict(case=case['name'], sha256=sha256(content).hexdigest(), matrix=matrix_hash,
                    start=start_hash, arm=args.arm, cpu=args.cpu, repetition=args.repetition,
                    form=args.form, historical=args.historical, thresholds=args.thresholds,
                    integer_days=args.integer_days, warm=args.warm, start_kind=args.start_kind,
                    rows=matrix.A.shape[0], columns=matrix.A.shape[1], nnz=matrix.A.nnz,
                    start_kg=start_kg, seconds_limit=args.seconds, build_seconds=build_seconds,
                    start_seconds=start_seconds, shared_mining=shared)
    if args.report_prepared:
        print(json.dumps(dict(prepared=True, **metadata), allow_nan=False), flush=True)
    solve = {'highs': highs, 'gurobi': gurobi}.get(args.arm, native)
    with redirect_stdout(sys.stderr):
        status,x,bound,nodes,pivots,seconds,version,settings,stats,import_seconds = solve(
            matrix,start,args,json.loads(args.options))
    result = None if x is None else check(case,matrix,x,float(matrix.c@np.asarray(x)))
    if result is not None and not result['valid']:
        raise RuntimeError(f"invalid incumbent {result}")
    if bound is None or not math.isfinite(bound):
        bound = None
    return dict(**metadata, version=version, status=status,
                score=None if result is None else result['score_kg'],
                bound=None if bound is None else -bound*matrix.score_scale,
                result=result, seconds=seconds, import_seconds=import_seconds,
                pipeline_seconds=build_seconds+start_seconds+import_seconds+seconds,
                nodes=nodes, pivots=pivots, settings=settings, diagnostics=stats)



def campaign(args):
    manifest = json.loads((args.corpus/'manifest.json').read_text())
    paths = []
    for name,record in sorted(manifest.items()):
        size = name.split('-')[0]
        if args.group!='all' and record['group']!=args.group:
            continue
        if args.cases and name not in args.cases or size not in args.sizes:
            continue
        paths.append((args.corpus/f'{name}.json',record))
    if not paths:
        raise ValueError("empty campaign")
    arms = [arm.split('=',1) for arm in args.arms]
    extra = json.loads(args.arm_options)
    warm_sizes = [size for size in args.sizes if args.start=='warm' or
                  args.start=='auto' and size=='cluster44']
    args.out.mkdir(parents=True,exist_ok=False)

    def lane(cpu, cases):
        env = dict(os.environ, OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", MKL_NUM_THREADS="1")
        with (args.out/f'cpu-{cpu}.jsonl').open('w') as out:
            for i,(path,expected) in enumerate(cases):
                for rep in range(args.repeat):
                    offset = (i+rep+cpu)%len(arms)
                    for arm,module in arms[offset:]+arms[:offset]:
                        key = 'highs' if arm.startswith('highs') else arm
                        cmd = [sys.executable,__file__,'one',str(path),key,
                               '--form',args.form,'--seconds',str(args.seconds),
                               '--gap',str(args.gap),'--mining-rounds',str(args.mining_rounds),'--options',json.dumps(extra.get(arm,{})),
                               '--cpu',str(cpu),'--repetition',str(rep+1),'--start-kind',args.start_kind,
                               '--report-prepared']
                        for flag, enabled in [('--historical', args.historical),
                                              ('--thresholds', args.thresholds),
                                              ('--integer-days', args.integer_days),
                                              ('--warm',path.stem.split('-')[0] in warm_sizes)]:
                            if enabled:
                                cmd.append(flag)
                        if args.trace:
                            cmd.extend(['--trace',str((args.out/f'{path.stem}-{arm}-{rep}.log').resolve())])
                        env['PYTHONPATH'] = os.pathsep.join([module,os.environ.get('PYTHONPATH','')])
                        began = perf_counter()
                        try:
                            p = subprocess.run(cmd, env=env, capture_output=True, text=True,
                                               timeout=args.seconds + 6)
                        except subprocess.TimeoutExpired as error:
                            raw = error.stdout or b''
                            if isinstance(raw, bytes):
                                raw = raw.decode(errors='replace')
                            first = next((line for line in raw.splitlines() if line.startswith('{')), None)
                            prepared = None if first is None else json.loads(first)
                            if prepared is None or not prepared.pop('prepared', False):
                                raise RuntimeError('worker stalled before preparing the model') from error
                            # The subprocess deadline exceeded the nominal solve time. A killed
                            # process has no returned incumbent, proof, or work counters.
                            r = dict(**prepared, version=None, status='worker_timeout',
                                     score=None, bound=None, result=None, seconds=perf_counter()-began,
                                     import_seconds=None, pipeline_seconds=perf_counter()-began,
                                     nodes=None, pivots=None, settings=extra.get(arm,{}), diagnostics={})
                        else:
                            if p.returncode != 0:
                                raise RuntimeError((cmd,p.stdout,p.stderr))
                            records = [line for line in p.stdout.splitlines() if line.startswith('{')]
                            r = json.loads(records[-1])
                        r['arm'] = arm
                        if not args.historical and not args.thresholds and not args.integer_days and not args.mining_rounds and args.form=='pruned':
                            assert r['matrix']==expected['matrix']
                            if args.start_kind=='minimum':
                                assert r['start'] is None or r['start']==expected['start']
                        assert r['sha256']==expected['input']
                        print(json.dumps(r,allow_nan=False),file=out,flush=True)

    with ThreadPoolExecutor(max_workers=len(args.cpus)) as pool:
        futures = [pool.submit(lane,cpu,paths[i::len(args.cpus)]) for i,cpu in enumerate(args.cpus)]
        for f in futures:
            f.result()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command',required=True)
    for cmd in ['one','campaign']:
        sub = commands.add_parser(cmd)
        sub.add_argument('--form',choices=['tight','pruned'],default='pruned')
        sub.add_argument('--historical',action='store_true')
        sub.add_argument('--thresholds',action='store_true')
        sub.add_argument('--integer-days',action='store_true')
        sub.add_argument('--seconds',type=float,default=15.)
        sub.add_argument('--gap',type=float,default=0.)
        sub.add_argument('--mining-rounds',type=int,choices=range(6),default=0)
        sub.add_argument('--start-kind',choices=['minimum','improved'],default='minimum')
        if cmd=='one':
            sub.add_argument('case',type=Path)
            sub.add_argument('arm')
            sub.add_argument('--options',default='{}')
            sub.add_argument('--repetition',type=int,default=1)
            sub.add_argument('--cpu',type=int)
            sub.add_argument('--warm',action='store_true')
            sub.add_argument('--report-prepared',action='store_true')
            sub.add_argument('--trace',type=str)
        else:
            sub.add_argument('corpus',type=Path)
            sub.add_argument('out',type=Path)
            sub.add_argument('--arms',nargs='+',required=True, metavar='LABEL=PYTHONPATH')
            sub.add_argument('--arm-options',default='{}')
            sub.add_argument('--sizes',nargs='+',default=['large','cluster44'])
            sub.add_argument('--cases',nargs='+')
            sub.add_argument('--cpus',nargs='+',type=int,default=[min(os.sched_getaffinity(0))])
            sub.add_argument('--start',choices=['warm','cold','auto'],default='auto')
            sub.add_argument('--repeat',type=int,default=1)
            sub.add_argument('--group',choices=['development','holdout','qualification','blind','all'],default='development')
            sub.add_argument('--trace',action='store_true')
    args = parser.parse_args()
    if args.mining_rounds and args.integer_days:
        parser.error('--mining-rounds requires the time-variable formulation')
    if args.command=='one':
        print(json.dumps(worker(args),allow_nan=False))
    else:
        campaign(args)


if __name__=='__main__':
    main()
