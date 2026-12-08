"""Independent integration/oracle checks for opt-in root improvements."""
from itertools import product
import json,random,math
import pytest
from lp_ip_craft import Model,NativeOptions,Cancellation,solve

def model(c,A,lo,up,rl,ru,kinds,sense='maximize'):
    indptr=[0];indices=[];values=[]
    for row in A:
        for j,v in enumerate(row):
            if v: indices.append(j);values.append(float(v))
        indptr.append(len(indices))
    return Model(objective=c,lower=lo,upper=up,row_lower=rl,row_upper=ru,kinds=kinds,sense=sense,indptr=indptr,indices=indices,values=values)

def run(m,**kw):return solve(m,backend='native',backend_options=NativeOptions(decompose=False,**kw))

@pytest.mark.parametrize("work", [0, 2_000_000])
def test_reliability_probes_on_large_model_follow_the_work_budget(work):
    # The previous dimension gate rejected this triangle with fixed padding.
    padding = [0.] * 1027
    triangle = [[1., 1., 0.], [0., 1., 1.], [1., 0., 1.]]
    m = model([1.] * 3 + padding, [row + padding for row in triangle],
              [0.] * 1030, [1.] * 3 + padding, [-math.inf] * 3, [1.] * 3,
              ["binary"] * 3 + ["continuous"] * 1027)
    result = run(m, reliability_branching=True, branch_probe_work=work,
                 mip_diagnostics=True, mip_presolve=False, coefficient_tightening=False,
                 objective_lattice=False)
    assert result.status == "optimal" and result.evaluation.objective == 1.
    diagnostics = result.backend.effective_options
    probes = int(diagnostics["diagnostics.strong_branch_probes"])
    charged = int(diagnostics["diagnostics.strong_branch_work"])
    assert bool(probes) == bool(work)
    assert charged <= work

@pytest.mark.parametrize('field,value',[('mip_presolve_rounds',33),('mip_cut_rounds',51),('mip_cut_limit',0),('mip_cut_limit',65),('cut_exact_work',100_000_001),('heuristic_lp_calls',129),('branching_score','invalid'),('branch_trace_limit',257),('pseudocost_min_step',-.1),('pseudocost_min_step',math.nan)])
def test_control_validation_before_cancellation(field,value):
    m=model([1.],[],[0.],[1.],[],[],['binary']);c=Cancellation();c.cancel()
    with pytest.raises(ValueError):solve(m,backend='native',cancellation=c,backend_options=NativeOptions(**{field:value}))

def test_gmi_root_strengthens_both_senses_and_preserves_user_start():
    for sense,sign in [('maximize',1),('minimize',-1)]:
        m=model([sign,sign],[[2.,2.]],[0.,0.],[2.,2.],[-math.inf],[3.],['integer']*2,sense)
        # GMI on the unreduced model: presolve would tighten 2x+2y<=3 first.
        # Without the objective lattice the checked start cannot close the
        # root at the LP bound, so the cut round runs.
        r=solve(m,backend='native',start=[1.,0.],backend_options=NativeOptions(gmi_cuts=True,mip_cut_rounds=4,decompose=False,mip_presolve=False,coefficient_tightening=False,objective_lattice=False))
        assert r.status=='optimal' and abs(r.evaluation.objective-sign)<1e-7
        d=r.backend.effective_options;stages=json.loads(d['diagnostics.root_stages'])
        assert int(d['diagnostics.gmi_cuts'])>0 and int(d['diagnostics.root_basis_reuses'])>0
        assert abs(stages[0]['objective']-1.5*sign)<1e-7
        assert abs(stages[-1]['objective']-sign)<1e-7

def test_checked_start_closes_an_integer_objective_at_the_root_lp_bound():
    # The LP bound 1.5 rounds to the checked start's objective 1 on the
    # objective lattice, so the root closes without a cut round or branching.
    for sense,sign in [('maximize',1),('minimize',-1)]:
        m=model([sign,sign],[[2.,2.]],[0.,0.],[2.,2.],[-math.inf],[3.],['integer']*2,sense)
        r=solve(m,backend='native',start=[1.,0.],backend_options=NativeOptions(gmi_cuts=True,mip_cut_rounds=4,decompose=False,mip_presolve=False,coefficient_tightening=False,mip_diagnostics=True))
        d=r.backend.effective_options
        assert r.status=='optimal' and r.nodes==1 and r.evaluation.objective==sign
        assert r.best_bound==pytest.approx(sign)
        assert d['diagnostics.certified_gap_at_root']=='true' and d['diagnostics.gmi_cuts']=='0'
        assert len(json.loads(d['diagnostics.root_stages']))==1

def test_combined_mode_shared_limits_keep_safe_bounds_and_checked_start():
    m=model([1.,1.],[[2.,2.]],[0.,0.],[2.,2.],[-math.inf],[3.],['integer']*2)
    for cap in [1,2,5]:
        r=solve(m,backend='native',start=[1.,0.],backend_options=NativeOptions(gmi_cuts=True,mir_cuts=True,node_limit=cap,iteration_limit=20))
        assert r.nodes<=cap and r.iterations<=20
        assert r.evaluation.feasible_candidate and r.evaluation.objective>=1
        assert r.best_bound is None or r.best_bound>=1-1e-7
        if cap==1: assert r.status=='node_limit'


def test_root_heuristics_do_not_change_proof_or_drop_feasible_candidates():
    m=model([1.,1.,1.],[[1.,1.,0.],[0.,1.,1.],[1.,0.,1.]],[0.]*3,[1.]*3,[-math.inf]*3,[1.]*3,['binary']*3)
    r=run(m,root_heuristics=True,heuristic_lp_calls=8,node_limit=20)
    assert r.status=='optimal' and r.evaluation.feasible_candidate and r.evaluation.objective==1
    d=r.backend.effective_options
    assert int(d['diagnostics.root_heuristic_lp_calls'])<=8
    assert int(d['diagnostics.root_heuristic_candidates'])>0

def test_random_general_integer_modes_against_exhaustive_independent_oracle():
    rng=random.Random(27018)
    for case in range(65):
        n=4+case%3;m=3+case%2
        A=[[rng.randrange(-4,5)for _ in range(n)]for _ in range(m)]
        c=[float(rng.randrange(-5,6))for _ in range(n)]
        lo=[-1.]*n;up=[1.+case%2]*n
        witness=[rng.randrange(-1,int(up[j])+1)for j in range(n)]
        activity=[sum(a*v for a,v in zip(row,witness))for row in A]
        rl=[v-rng.randrange(4)for v in activity];ru=[v+rng.randrange(4)+.5 for v in activity]
        sense='minimize'if case%2 else'maximize'
        feasible=[sum(a*v for a,v in zip(c,x))for x in product(range(-1,int(up[0])+1),repeat=n)if all(l<=sum(a*v for a,v in zip(row,x))<=u for row,l,u in zip(A,rl,ru))]
        optimum=(min if sense=='minimize'else max)(feasible)
        mod=model(c,A,lo,up,rl,ru,['integer']*n,sense)
        for controls in [dict(mip_presolve=True,coefficient_tightening=True,dual_presolve=True),dict(gmi_cuts=True,mir_cuts=True,mip_cut_rounds=3),dict(mip_presolve=True,coefficient_tightening=True,gmi_cuts=True,mir_cuts=True,root_heuristics=True,mip_cut_rounds=3,branching_score='product',pseudocost_min_step=.01,branch_trace_limit=4)]:
            r=run(mod,**controls)
            assert r.status=='optimal',(case,controls,r.status,r.message)
            assert r.evaluation.feasible_candidate and abs(r.evaluation.objective-optimum)<1e-6,(case,controls,r.evaluation.objective,optimum)
            if r.best_bound is not None:
                assert r.best_bound<=optimum+1e-6 if sense=='minimize'else r.best_bound>=optimum-1e-6
            trace=r.backend.effective_options.get('diagnostics.branch_trace')
            if trace:assert len(json.loads(trace))<=4

def test_rens_incumbents_are_feasible_budgeted_and_keep_the_exhaustive_optimum():
    rng=random.Random(28005);found=0
    for case in range(40):
        n=10+case%4;m=3
        A=[[rng.randrange(1,15)for _ in range(n)]for _ in range(m)]
        c=[float(rng.randrange(1,20))for _ in range(n)]
        ru=[sum(row)*.45 for row in A]
        optimum=max(sum(a*v for a,v in zip(c,x))for x in product((0,1),repeat=n)if all(sum(a*v for a,v in zip(row,x))<=u for row,u in zip(A,ru)))
        mod=model(c,A,[0.]*n,[1.]*n,[-math.inf]*m,ru,['binary']*n)
        for limit in [None,40]:
            r=run(mod,gmi_cuts=True,mir_cuts=True,root_heuristics=True,heuristic_lp_calls=4,node_limit=limit)
            d=r.backend.effective_options
            assert int(d['diagnostics.root_rens_nodes'])<=50*4
            if limit:assert r.nodes<=limit
            assert r.evaluation.feasible_candidate
            if r.status=='optimal':assert abs(r.evaluation.objective-optimum)<1e-6,(case,r.evaluation.objective,optimum)
            else:assert r.evaluation.objective<=optimum+1e-6 and (r.best_bound is None or r.best_bound>=optimum-1e-6)
            found+=int(d['diagnostics.root_rens_candidates'])
        assert run(mod).evaluation.objective==pytest.approx(optimum)
    assert found>0

def test_default_presolve_keeps_the_feasible_set_and_matches_rust():
    o=NativeOptions()
    assert (o.mip_presolve,o.coefficient_tightening,o.dual_presolve)==(True,True,False)
    for sense,sign in [('maximize',1),('minimize',-1)]:
        m=model([sign,sign],[[2.,2.]],[0.,0.],[1.,1.],[-math.inf],[3.],['binary']*2,sense)
        r=solve(m,backend='native',backend_options=NativeOptions(decompose=False,mip_diagnostics=True))
        d=r.backend.effective_options
        # Python and Rust defaults agree, and the default path runs MIP presolve.
        assert (d['mip_presolve'],d['coefficient_tightening'],d['dual_presolve'])==('true','true','false')
        assert int(d['diagnostics.mip_presolve_rounds'])>=1 and int(d['diagnostics.mip_presolve_coefficients'])>=1
        assert r.status=='optimal' and abs(r.evaluation.objective-sign)<1e-7


def test_root_only_reoptimizes_added_cuts():
    m = model([1., 1.], [[2., 2.]], [0., 0.], [2., 2.], [-math.inf], [3.], ["integer"] * 2)
    controls = dict(decompose=False, mip_presolve=False, coefficient_tightening=False,
                    mip_diagnostics=True, gmi_cuts=True, root_only=True,
                    objective_lattice=False)
    limited = solve(m, backend="native", start=[1., 0.],
                    backend_options=NativeOptions(node_limit=1, **controls))
    root = solve(m, backend="native", start=[1., 0.], backend_options=NativeOptions(**controls))
    assert limited.status == "node_limit"
    assert root.status == "optimal"
    assert root.best_bound == pytest.approx(1.)
    stages = json.loads(root.backend.effective_options["diagnostics.root_stages"])
    assert stages[0]["objective"] == pytest.approx(1.5)
    assert stages[-1]["objective"] == pytest.approx(1.)
    assert stages[-1]["rows"] > stages[0]["rows"]
    assert root.evaluation.feasible_candidate


def test_root_only_keeps_bound_and_does_not_solve_branch_children():
    m = model([1., 1.], [[2., 2.]], [0., 0.], [2., 2.], [-math.inf], [3.], ["integer"] * 2)
    result = solve(m, backend="native", start=[1., 0.], backend_options=NativeOptions(
        node_limit=None, root_only=True, mip_diagnostics=True, decompose=False,
        mip_presolve=False, coefficient_tightening=False, objective_lattice=False))
    assert result.status == "node_limit"
    assert result.nodes == 1
    assert result.best_bound == pytest.approx(1.5)
    assert result.evaluation.feasible_candidate
    trace = json.loads(result.backend.effective_options["diagnostics.mip_search"])
    assert trace["totals"]["max_depth"] == 0


def test_presolve_probe_patience_preserves_checked_optimum():
    n = 12
    m = model([1.] * n, [[1.] * n], [0.] * n, [1.] * n, [-math.inf], [float(n)], ["binary"] * n)
    full = run(m, mip_diagnostics=True)
    limited = run(m, mip_diagnostics=True, mip_probe_patience=3, mip_probe_terms=100_000)
    assert limited.status == full.status == "optimal"
    assert limited.evaluation.feasible_candidate
    assert limited.evaluation.objective == full.evaluation.objective
    counters = limited.backend.effective_options
    assert int(counters["diagnostics.mip_presolve_probed"]) == 3
    assert int(counters["diagnostics.mip_presolve_probe_no_fixing_limit"]) == 1


def test_preroot_jump_supplies_a_checked_candidate_without_a_caller_start():
    m = model([1., 1., 1.], [[1., 1., 1.]], [0.] * 3, [1.] * 3,
              [1.], [math.inf], ["binary"] * 3, "minimize")
    result = run(m, preroot_jump_effort=10_000, mip_diagnostics=True)
    assert result.status == "optimal"
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == 1.
    assert result.backend.start_status == "not_provided"
    assert result.backend.effective_options["diagnostics.preroot_jump_found"] == "1"


def test_physical_compaction_keeps_both_one_sided_constraint_directions():
    m = model([1., 2., -1.], [[1., 1., 0.], [0., 1., 1.], [1., 5., 4.]],
              [0.] * 3, [1.] * 3, [1., -math.inf, -math.inf], [math.inf, 1., math.inf],
              ["binary"] * 3, "minimize")
    for root_only in (False, True):
        result = run(m, mip_presolve=False, singleton_presolve=False, root_only=root_only,
                     mip_compact_free_rows=True, mip_diagnostics=True)
        counters = result.backend.effective_options
        assert counters["diagnostics.mip_presolve_compacted_free_rows"] == "1"
        assert result.status == "optimal"
        assert result.best_bound == 0.
        assert result.evaluation.feasible_candidate
        assert result.evaluation.objective == 0.


def test_root_only_visits_each_fractional_component():
    m = model([1., 1., 1., 1.], [[2., 2., 0., 0.], [0., 0., 2., 2.]],
              [0.] * 4, [1.] * 4, [-math.inf] * 2, [3.] * 2, ["binary"] * 4, "maximize")
    for workers in (1, 2):
        result = solve(m, backend="native", backend_options=NativeOptions(
            root_only=True, presolve=False, decompose=True, decomposition_min_variables=2,
            objective_lattice=False, incumbent_heuristic=False, component_threads=workers,
            component_parallel_min_entries=0, mip_diagnostics=True))
        assert result.status == "node_limit"
        assert result.nodes == 2
        assert result.best_bound == pytest.approx(3.)
        counters = result.backend.effective_options
        assert counters["diagnostics.component_roots_complete"] == "true"
        parts = json.loads(counters["diagnostics.components"])
        assert [part["nodes"] for part in parts] == [1, 1]


def test_plateau_uses_a_checked_incumbent_after_root_reoptimization():
    m = model([1., 1.], [[2., 2.]], [0., 0.], [2., 2.], [-math.inf], [3.], ["integer"] * 2)
    result = solve(m, backend="native", start=[1., 0.], backend_options=NativeOptions(
        gmi_cuts=True, mip_presolve=False, mip_plateau_tolerance=1e-7, mip_diagnostics=True,
        objective_lattice=False))
    counters = result.backend.effective_options
    stages = json.loads(counters["diagnostics.root_stages"])
    assert counters["diagnostics.certified_gap_at_root"] == "true"
    assert stages[0]["bound"] == pytest.approx(1.5)
    assert stages[-1]["bound"] == pytest.approx(1.)
    assert result.status in ("optimal", "gap_limit")
    assert result.evaluation.feasible_candidate


def test_independent_components_can_each_run_the_root_cut_loop():
    m = model([1.] * 4, [[2., 2., 0., 0.], [0., 0., 2., 2.]], [0.] * 4,
              [2.] * 4, [-math.inf] * 2, [3.] * 2, ["integer"] * 4)
    result = solve(m, backend="native", backend_options=NativeOptions(
        root_only=True, component_root_loop=True, decomposition_min_variables=2,
        component_threads=1, root_propagation=False, mip_presolve=False,
        gmi_cuts=True, mip_diagnostics=True))
    counters = result.backend.effective_options
    assert counters["diagnostics.component_root_loop"] == "true"
    parts = json.loads(counters["diagnostics.components"])
    assert len(parts) == 2
    assert all(len(part["root_stages"]) > 1 for part in parts)
    assert result.status == "optimal"
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == 2.


def test_one_sided_retained_fixing_checks_the_opposite_binary_face():
    m = model([1., 1., 10., -1.], [[2., 2., 0., 0.]], [0.] * 4,
              [1., 1., 1., math.inf], [-math.inf], [3.],
              ["binary", "binary", "binary", "continuous"])
    result = solve(m, backend="native", start=[1., 0., 1., 0.], backend_options=NativeOptions(
        one_sided_mip=True, one_sided_root_fixing=True, presolve=False,
        objective_lattice=False, mip_diagnostics=True))
    counters = result.backend.effective_options
    assert int(counters["diagnostics.retained_root_tests"]) > 0
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == 11.
    assert result.status == "optimal"


def test_zero_half_reoptimizes_and_closes_the_binary_triangle():
    m = model([1.] * 3, [[1., 1., 0.], [0., 1., 1.], [1., 0., 1.]], [0.] * 3,
              [1.] * 3, [-math.inf] * 3, [1.] * 3, ["binary"] * 3)
    result = run(m, zero_half_cuts=True, root_only=True, mip_presolve=False,
                 objective_lattice=False, mip_diagnostics=True)
    counters = result.backend.effective_options
    assert int(counters["diagnostics.zero_half_cuts"]) > 0
    stages = json.loads(counters["diagnostics.root_stages"])
    assert stages[0]["bound"] == pytest.approx(1.5)
    assert stages[-1]["bound"] == pytest.approx(1.)
    assert result.status == "optimal"
    assert result.evaluation.feasible_candidate
    assert result.evaluation.objective == 1.
