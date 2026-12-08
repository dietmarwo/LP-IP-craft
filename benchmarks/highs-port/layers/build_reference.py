#!/usr/bin/env python3
"""Compile the instrumented reference against a pinned static HiGHS build."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
import re
import shlex
import subprocess

PIN = "06bd91ac81e83f29c36d9bbc99c5966e8882f180"
RELEASE = "f3f113d230429a8c0014b12ab0dd1a3847e58c55"
HERE = Path(__file__).resolve().parent
PREFIX = '#include "reference.hpp"\n'


def anchored(source, original, replacement):
    if source.count(original) != 1:
        raise ValueError(f"ambiguous or missing reference anchor: {original}")
    return source.replace(original, replacement)


def heuristic(source):
    start = source.index("void HighsPrimalHeuristics::RENS(")
    end = source.index("void HighsPrimalHeuristics::RINS(")
    before, after = source[:start], source[end:]
    source = anchored(
        source[start:end], "  heurlp.setAdjustSymmetricBranchingCol(false);",
        "  layer_reference::parent(mipsolver.submip_level, heurlp.getLpSolver());\n"
        "  heurlp.setAdjustSymmetricBranchingCol(false);",
    )
    source = anchored(
        source, "    heurlp.flushDomain(localdom);",
        "    const bool transition = layer_reference::begin_transition(\n"
        "        mipsolver.submip_level, trace_step + 1, heurlp.getLpSolver());\n"
        "    heurlp.flushDomain(localdom);\n"
        "    if (transition) layer_reference::end_transition();",
    )
    return before + anchored(
        source, "    trace_decisions = 0;\n    heur.evaluateNode();",
        "    trace_decisions = 0;\n"
        "    {\n"
        "      layer_reference::Visit record(mipsolver.submip_level, trace_step, heurlp.getLpSolver());\n"
        "      heur.evaluateNode();\n"
        "    }",
    ) + after


def relaxation(source):
    anchor = "    lpsolver.changeColsBounds(numChgCols, domain.getChangedCols().data(),"
    source = anchored(source, anchor,
        "    layer_reference::bounds(numChgCols, chgCols, colLbBuffer.data(), colUbBuffer.data());\n" + anchor)
    return anchored(
        source, '    mipsolver.profiling_->solveCall("LP2", mipsolver.submip);\n    callstatus = lpsolver.optimizeLp();',
        '    mipsolver.profiling_->solveCall("LP2", mipsolver.submip);\n'
        '    layer_reference::before(lpsolver);\n'
        '    callstatus = lpsolver.optimizeLp();\n'
        '    layer_reference::after(lpsolver);',
    )


def simplex(source):
    source = anchored(
        source, "void HEkkDual::iterate() {",
        "void HEkkDual::iterate() {\n  if (!rebuild_reason) layer_reference::first_iteration(ekk_instance_);",
    )
    source = anchored(
        source, "void HEkkDual::rebuild() {",
        'void HEkkDual::rebuild() {\n'
        '  if (auto* f = layer_reference::trace)\n'
        '    std::fprintf(f, "rebuild %lld %lld %lld\\n", (long long)ekk_instance_.iteration_count_,\n'
        '                 (long long)solve_phase, (long long)rebuild_reason);',
    )
    anchor = "  if (isBadBasisChange()) return;\n\n  analysis->simplexTimerStart(IterateFtranClock);"
    return anchored(source, anchor,
        "  if (isBadBasisChange()) return;\n"
        "  if (auto* f = layer_reference::trace) {\n"
        '    if (row_out < 0 || rebuild_reason) {\n'
        '      std::fprintf(f, "rejected %lld %lld %lld\\n", (long long)ekk_instance_.iteration_count_,\n'
        '                   (long long)solve_phase, (long long)rebuild_reason);\n'
        '    } else {\n'
        '    std::fprintf(f, "pivot %lld %lld %lld %lld %lld %d %a %a %a %a",\n'
        '                 (long long)ekk_instance_.iteration_count_, (long long)solve_phase,\n'
        '                 (long long)row_out, (long long)variable_out, (long long)variable_in,\n'
        '                 int(edge_weight_mode), ekk_instance_.dual_edge_weight_[row_out],\n'
        '                 delta_primal, alpha_row, theta_dual);\n'
        '    for (HighsInt i = 0; i < dualRow.workCount; ++i)\n'
        '      std::fprintf(f, " %lld %a", (long long)dualRow.workData[i].first, dualRow.workData[i].second);\n'
        "    std::fputc('\\n', f);\n"
        "    }\n"
        "  }\n\n"
        "  analysis->simplexTimerStart(IterateFtranClock);")


def factor(source):
    source = '#include "factor_tape.hpp"\n' + source
    source = anchored(source, "  // Possibly use the refactorization information!\n",
        "  layer_factor::build_input(num_col, num_row, num_basic, basic_index, a_start, a_index, a_value,\n"
        "                            pivot_threshold, pivot_tolerance, refactor_info_.use);\n"
        "  // Possibly use the refactorization information!\n")
    source = anchored(source, "    if (!rank_deficiency) return 0;",
        "    if (!rank_deficiency) {\n"
        "      layer_factor::checkpoint(*this, update_method, basic_index, num_row, u_total_x, true,\n"
        "                               build_synthetic_tick, rank_deficiency);\n"
        "      return 0;\n"
        "    }")
    source = anchored(source,
        "  factor_timer.stop(FactorInvert, factor_timer_clock_pointer);\n  return rank_deficiency;",
        "  factor_timer.stop(FactorInvert, factor_timer_clock_pointer);\n"
        "  layer_factor::checkpoint(*this, update_method, basic_index, num_row, u_total_x, false,\n"
        "                           build_synthetic_tick, rank_deficiency);\n"
        "  return rank_deficiency;")
    for direction, label in [("ftran", "Ftran"), ("btran", "Btran")]:
        begin = source.index(f"void HFactor::{direction}Call(HVector& vector")
        end = source.index(f"void HFactor::{direction}Call(std::vector<double>", begin)
        snippet = source[begin:end]
        snippet = anchored(snippet,
            "  const bool use_indices = vector.count >= 0;",
            f"  layer_factor::before_vector('{direction[0].upper()}', vector, expected_density);\n"
            "  const bool use_indices = vector.count >= 0;")
        anchor = f"  factor_timer.stop(Factor{label}, factor_timer_clock_pointer);"
        snippet = anchored(snippet, anchor, anchor + "\n  layer_factor::after_vector(vector);")
        source = source[:begin] + snippet + source[end:]
    return anchored(source, "  if (update_method == kUpdateMethodFt) updateFT(aq, ep, *iRow);",
        "  if (update_method == kUpdateMethodFt) {\n"
        "    updateFT(aq, ep, *iRow);\n"
        "    layer_factor::after_update(*this, *aq, *ep, *iRow, u_total_x);\n"
        "  }")


def simplex_factor(source):
    source = '#include "factor_tape.hpp"\n' + simplex(source)
    anchor = "  ekk_instance_.total_synthetic_tick_ += DSE_Vector->synthetic_tick;"
    source = anchored(source, anchor, anchor + "\n"
        "  layer_factor::clock_add(col_aq.synthetic_tick, DSE_Vector->synthetic_tick);")
    anchor = "  ekk_instance_.updateFactor(&col_aq, &row_ep, &row_out, &rebuild_reason);"
    return anchored(source, anchor, anchor + "\n"
        "  layer_factor::clock_check(ekk_instance_.iteration_count_,\n"
        "      ekk_instance_.info_.update_count, ekk_instance_.info_.update_limit,\n"
        "      ekk_instance_.build_synthetic_tick_, ekk_instance_.total_synthetic_tick_, rebuild_reason);")


def dual_rhs(source):
    source = '#include "dual_tape.hpp"\n' + source
    begin = source.index("void HEkkDualRHS::chooseNormal(")
    end = source.index("void HEkkDualRHS::chooseMultiGlobal(", begin)
    scan = source[begin:end]
    anchor = "  if (workCount == 0) {"
    scan = anchored(scan, anchor,
        "  const auto seed = layer_dual::state(ekk_instance_.random_);\n" + anchor +
        "\n    layer_dual::scan(*this, seed, 0, -1, 0., false);")
    scan = anchored(scan, "    *chIndex = bestIndex;\n  } else {",
        "    layer_dual::scan(*this, seed, randomStart, bestIndex, bestMerit, false);\n"
        "    *chIndex = bestIndex;\n  } else {")
    scan = anchored(scan, "    if (createListAgain) {",
        "    layer_dual::scan(*this, seed, randomStart, bestIndex, bestMerit, createListAgain);\n"
        "    if (createListAgain) {")
    source = source[:begin] + scan + source[end:]
    return anchored(source, "\n}\n\nvoid HEkkDualRHS::assessOptimality()",
        "\n  layer_dual::infeasibilities(*this, columnDensity);\n}\n\n"
        "void HEkkDualRHS::assessOptimality()")


def dual_phase(source):
    source = '#include "dual_tape.hpp"\n' + simplex_factor(source)
    anchor = "  if (!rebuild_reason) layer_reference::first_iteration(ekk_instance_);"
    source = anchored(source, anchor,
        "  if (!rebuild_reason && layer_reference::first_iteration(ekk_instance_))\n"
        "    layer_dual::phase_entry(ekk_instance_, dualRHS, solve_phase,\n"
        "                             int32_t(edge_weight_mode), force_phase2);")
    start = source.index("void HEkkDual::iterate()")
    end = source.index("void HEkkDual::iterateTasks()", start)
    body = source[start:end]
    anchor = "  updatePivots();"
    body = anchored(body, anchor,
        "  const auto before_pivot = ekk_instance_.iteration_count_;\n" + anchor +
        "\n  if (before_pivot != ekk_instance_.iteration_count_)\n"
        "    layer_dual::phase_pivot(ekk_instance_, row_out, variable_in, variable_out, rebuild_reason);")
    return source[:start] + body + source[end:]


def dual_row(source):
    source = '#include "dual_tape.hpp"\n' + source
    source = anchored(source, "\n}\n\nvoid HEkkDualRow::chooseJoinpack(",
        "\n  layer_dual::possible(*this);\n}\n\nvoid HEkkDualRow::chooseJoinpack(")
    begin = source.index("HighsInt HEkkDualRow::chooseFinal()")
    end = source.index("bool HEkkDualRow::chooseFinalWorkGroupQuad()", begin)
    body = anchored(source[begin:end], "return -1;", "return layer_dual::final_choice(*this, -1);")
    body = anchored(body, "return 0;", "return layer_dual::final_choice(*this, 0);")
    return source[:begin] + body + source[end:]


def simplex_state(source):
    source = '#include "dual_tape.hpp"\n' + source
    anchor = "void HEkk::initialiseSimplexLpRandomVectors() {"
    source = anchored(source, anchor, anchor +
        "\n  const auto initial_state = layer_dual::state(random_);")
    anchor = "    numTotRandomValue[i] = random.fraction();\n  }"
    source = anchored(source, anchor, anchor + "\n  layer_dual::random_init(*this, initial_state);")
    anchor = "  status_.has_ar_matrix = true;"
    source = anchored(source, anchor, anchor + "\n  layer_dual::pricing_matrix(*this);")
    anchor = "  ar_matrix_.update(variable_in, variable_out, lp_.a_matrix_);"
    source = anchored(source, anchor, anchor + "\n  layer_dual::matrix_update(variable_in, variable_out);")
    anchor = "  row_ap.clear();\n"
    source = anchored(source, anchor, "  const double pre_price_density = info_.row_ap_density;\n" + anchor)
    anchor = "  analysis_.simplexTimerStop(PriceClock);"
    return anchored(source, anchor,
        "  layer_dual::price(*this, quad_precision, pre_price_density, row_ep, row_ap);\n" + anchor)


def initial_sweep(source):
    source = '#include "sweep_tape.hpp"\n' + source
    anchor = "  postsolve_stack.removedModelFixedCol(col, fixval, cost, col_nnz, nullptr,"
    source = anchored(source, anchor, "  layer_sweep::fixed(col, fixval, cost);\n" + anchor)
    anchor = "      postsolve_stack.removedModelFixedCol("
    source = anchored(source, anchor,
        "      layer_sweep::fixed(iCol, lp_.col_lower_[iCol], lp_.col_cost_[iCol]);\n" + anchor)
    source = re.sub(r"^( +)postsolve_stack\.redundantRow\((i?Row|row)\);",
                    r"\1layer_sweep::redundant(\2);\n\1postsolve_stack.redundantRow(\2);",
                    source, flags=re.M)
    anchor = "  postsolve_stack.singletonRow(row, col, val, lowerTightened, upperTightened);"
    return anchored(source, anchor,
        "  layer_sweep::singleton(row, postsolve_stack.getOrigColIndex(col), val,"
        " lowerTightened, upperTightened);\n" + anchor)


def main_presolve(source):
    source = '#include "sweep_tape.hpp"\n' + source
    begin = source.index("HPresolve::Result HPresolve::singletonRow(")
    end = source.index("HPresolve::Result HPresolve::singletonCol(", begin)
    body = source[begin:end]
    anchor = "    postsolve_stack.redundantRow(row);"
    body = anchored(body, anchor,
        "    if (auto* log = layer_sweep::rule_trace())\n"
        '      std::fprintf(log, "main-redundant %d\\n", int(postsolve_stack.getOrigRowIndex(row)));\n'
        + anchor)
    anchor = "  postsolve_stack.singletonRow(row, col, val, lowerTightened, upperTightened);"
    body = anchored(body, anchor,
        "  if (auto* log = layer_sweep::rule_trace())\n"
        '    std::fprintf(log, "main-singleton %d %d %a %d %d %a %a\\n",\n'
        "                 int(postsolve_stack.getOrigRowIndex(row)),\n"
        "                 int(postsolve_stack.getOrigColIndex(col)), val, lowerTightened,\n"
        "                 upperTightened, lb, ub);\n" + anchor)
    source = source[:begin] + body + source[end:]
    for use_lower in ("true", "false"):
        anchor = f"      postsolve_stack.impliedEquation(row, {use_lower}, getRowVector(row));"
        source = anchored(source, anchor,
            "      if (auto* log = layer_sweep::rule_trace())\n"
            '        std::fprintf(log, "implied-equation %d %d %a\\n",\n'
            "                     int(postsolve_stack.getOrigRowIndex(row)),\n"
            f"                     {use_lower}, model->row_lower_[row]);\n" + anchor)
    begin = source.index("HPresolve::Result HPresolve::rowPresolve(")
    end = source.index("  // printf(\"row presolve: ", begin)
    body = source[begin:end]
    anchor = "      postsolve_stack.redundantRow(row);"
    body = anchored(body, anchor,
        "      if (auto* log = layer_sweep::rule_trace())\n"
        '        std::fprintf(log, "main-redundant %d\\n", int(postsolve_stack.getOrigRowIndex(row)));\n'
        + anchor)
    source = source[:begin] + body + source[end:]
    for name, side in (("Lower", "lower"), ("Upper", "upper")):
        begin = source.index(f"HPresolve::Result HPresolve::fixColTo{name}(")
        end = source.index("\n}\n", begin)
        body = source[begin:end]
        anchor = f"  postsolve_stack.fixedColAt{name}("
        body = anchored(body, anchor,
            "  if (auto* log = layer_sweep::rule_trace())\n"
            f'    std::fprintf(log, "fixed-{side} %d %a\\n",\n'
            "                 int(postsolve_stack.getOrigColIndex(col)), fixval);\n" + anchor)
        source = source[:begin] + body + source[end:]
    row_anchor = "      HPRESOLVE_CHECKED_CALL(rowPresolve(postsolve_stack, row));"
    col_anchor = "      HPRESOLVE_CHECKED_CALL(colPresolve(postsolve_stack, col, timing));"
    begin = source.index("HPresolve::Result HPresolve::initialRowAndColPresolve(")
    end = source.index("HPresolve::Result HPresolve::fastPresolveLoop(", begin)
    pass_code = source[begin:end]
    for anchor, axis in ((row_anchor, "row"), (col_anchor, "col")):
        title = "getOrigRowIndex" if axis == "row" else "getOrigColIndex"
        pass_code = anchored(pass_code, anchor,
            f"      const auto original = postsolve_stack.{title}({axis});\n"
            "      const auto count = postsolve_stack.numReductions();\n" + anchor +
            "\n      if (auto* log = layer_sweep::rule_trace())\n"
            "        if (postsolve_stack.numReductions() != count)\n"
            f'          std::fprintf(log, "{axis} %d %zu %zu\\n", int(original),\n'
            "                       count, postsolve_stack.numReductions());")
    source = source[:begin] + pass_code + source[end:]
    begin = source.index("HPresolve::Result HPresolve::doubletonEq(")
    end = source.index("HPresolve::Result HPresolve::singletonRow(", begin)
    doubleton = source[begin:end]
    anchor = "  HighsInt substcol;\n  HighsInt staycol;"
    doubleton = anchored(doubleton, anchor,
        "  if (auto* log = layer_sweep::rule_trace()) {\n"
        "    const auto j = Acol[nzPos1], k = Acol[nzPos2];\n"
        '    std::fprintf(log, "doubleton-input %d %d %d %d %d %a %a %a %a %a %a %a\\n",\n'
        "                 int(postsolve_stack.getOrigRowIndex(row)),\n"
        "                 int(postsolve_stack.getOrigColIndex(j)),\n"
        "                 int(postsolve_stack.getOrigColIndex(k)),\n"
        "                 int(colsize[j]), int(colsize[k]), Avalue[nzPos1], Avalue[nzPos2],\n"
        "                 model->row_upper_[row], model->col_lower_[j], model->col_upper_[j],\n"
        "                 model->col_lower_[k], model->col_upper_[k]);\n"
        "  }\n" + anchor)
    anchor = "  postsolve_stack.doubletonEquation(\n"
    doubleton = anchored(doubleton, anchor,
        "  if (auto* log = layer_sweep::rule_trace())\n"
        '    std::fprintf(log, "doubleton %d %d %d %a %a %a %d %d %a %a\\n",\n'
        "                 int(postsolve_stack.getOrigRowIndex(row)),\n"
        "                 int(postsolve_stack.getOrigColIndex(substcol)),\n"
        "                 int(postsolve_stack.getOrigColIndex(staycol)),\n"
        "                 substcoef, staycoef, rhs, lowerTightened, upperTightened,\n"
        "                 model->col_lower_[staycol], model->col_upper_[staycol]);\n" + anchor)
    return source[:begin] + doubleton + source[end:]


def zero_cost_singleton(source):
    source = '#include "sweep_tape.hpp"\n' + source
    anchor = "  postsolve_stack.zeroCostSingleton(row, col, model->row_lower_[row],"
    return anchored(source, anchor,
        "  if (auto* log = layer_sweep::rule_trace())\n"
        '    std::fprintf(log, "zero-singleton %d %d %a %a %a %a %a %a %a\\n",\n'
        "                 int(postsolve_stack.getOrigRowIndex(row)),\n"
        "                 int(postsolve_stack.getOrigColIndex(col)), coef, lb, ub,\n"
        "                 model->row_lower_[row], model->row_upper_[row],\n"
        "                 newRowLower, newRowUpper);\n" + anchor)


def free_singleton(source):
    source = '#include "sweep_tape.hpp"\n' + source
    anchor = "  postsolve_stack.freeColSubstitution(row, col, rhs, model->col_cost_[col],"
    return anchored(source, anchor,
        "  if (auto* log = layer_sweep::rule_trace()) {\n"
        "    double coefficient = 0.;\n"
        "    for (const auto& nz : getStoredRow())\n"
        "      if (nz.index() == col) coefficient = nz.value();\n"
        '    std::fprintf(log, "free-singleton %d %d %d %a %a %a\\n",\n'
        "                 int(postsolve_stack.getOrigRowIndex(row)),\n"
        "                 int(postsolve_stack.getOrigColIndex(col)), int(rowType),\n"
        "                 rhs, coefficient, model->col_cost_[col]);\n"
        "  }\n" + anchor)


def parallel_rows(source):
    source = '#include "sweep_tape.hpp"\n' + source
    anchor = "        postsolve_stack.duplicateRow(parallelRowCand, rowUpperTightened,"
    return anchored(source, anchor,
        "        if (auto* log = layer_sweep::rule_trace())\n"
        '          std::fprintf(log, "parallel-row %d %d %a %d %d %a %a\\n",\n'
        "                       int(postsolve_stack.getOrigRowIndex(parallelRowCand)),\n"
        "                       int(postsolve_stack.getOrigRowIndex(i)), rowScale,\n"
        "                       rowLowerTightened, rowUpperTightened,\n"
        "                       model->row_lower_[parallelRowCand],\n"
        "                       model->row_upper_[parallelRowCand]);\n" + anchor)


@dataclass
class Build:
    reference: Path
    source: Path
    output: Path
    old_source: str
    revision: str
    commands: list[str]

    def compile(self, path, transform=None):
        name = Path(path).name
        cpp = self.output / name
        if transform:
            body = subprocess.check_output(
                ["git", "-C", self.source, "show", f"{self.revision}:{path}"], text=True
            )
            cpp.write_text(PREFIX + transform(body))
        else:
            cpp = HERE / path
        template = path if transform else "highs/simplex/HEkkDual.cpp"
        line, = [cmd for cmd in self.commands if cmd.endswith("/" + template)]
        args = shlex.split(line)
        for flag in ("-MF", "-MT"):
            idx = args.index(flag)
            del args[idx:idx + 2]
        args.remove("-MD")
        args = [a.replace(self.old_source, str(self.source)) if a.startswith("-I") else a for a in args]
        obj = self.output / (name + ".o")
        args[args.index("-o") + 1] = str(obj)
        args[-1] = str(cpp)
        args.insert(1, "-I" + str(HERE))
        subprocess.run(args, cwd=self.reference, check=True)
        return str(obj)

    def link(self, output, objects):
        subprocess.run([
            "g++", *objects, "-Wl,--start-group", str(self.reference / "lib/libhighs.a"),
            str(self.reference / "lib/libhighs_extras.a"), "-Wl,--end-group",
            "-lz", "-pthread", "-ldl", "-o", str(self.output / output),
        ], check=True)


def redcost_replay(source):
    source = '#include "redcost_tape.hpp"\n' + source
    return anchored(
        source,
        "  const std::vector<double>& lpredcost = lp.getSolution().col_dual;\n"
        "  double lpobjective = lp.getObjective();",
        "  const std::vector<double>& lpredcost = layer_redcost::prices ?\n"
        "      *layer_redcost::prices : lp.getSolution().col_dual;\n"
        "  double lpobjective = layer_redcost::prices ? layer_redcost::objective : lp.getObjective();",
    ).replace(
        "if (boundChanges.size() <= 100 &&",
        "if (!layer_redcost::prices && boundChanges.size() <= 100 &&",
        1,
    )



def search_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    begin = source.index("HighsSearch::NodeResult HighsSearch::evaluateNode()")
    end = source.index("HighsSearch::NodeResult HighsSearch::branch()", begin)
    code = source[begin:end]
    code = anchored(code, "  return result;", r'''  if (auto* file = layer_search::trace)
    std::fprintf(file, "visit %d %d %d %d %a %a %d %d\n", int(mipsolver.submip_level),
                 int(inheuristic), int(getCurrentDepth()), int(result),
                 currnode.lp_objective, currnode.lower_bound,
                 int(domchgstack.size()), int(lp->getFractionalIntegers().size()));
  return result;''')
    source = source[:begin] + code + source[end:]
    begin = source.index("HighsSearch::NodeResult HighsSearch::branch()")
    end = source.index("bool HighsSearch::backtrack(", begin)
    code = source[begin:end]
    code = anchored(code, "  localdom.changeBound(currnode.branchingdecision);", r'''  if (auto* file = layer_search::trace)
    std::fprintf(file, "branch %d %d %d %d %a %d %a %a %a\n", int(mipsolver.submip_level),
                 int(inheuristic), int(getCurrentDepth()), int(currnode.branchingdecision.column),
                 currnode.branching_point, int(currnode.branchingdecision.boundtype),
                 currnode.branchingdecision.boundval, childLb, currnode.other_child_lb);
  localdom.changeBound(currnode.branchingdecision);''')
    source = source[:begin] + code + source[end:]
    # Exercise the original ranking block with supplied probe results. The
    # gain probes and node queue counts are sampled elsewhere.
    begin = source.index("  auto selectBestScore = [&](bool finalSelection) {")
    end = source.index("\n\n  HighsLpRelaxation::Playground", begin)
    return source + r'''
HighsInt layer_search::rank_candidates(
    const HighsPseudocost& pseudocost,
    const std::vector<std::pair<HighsInt, double>>& fracints,
    std::vector<double>& upscore, std::vector<double>& downscore,
    std::vector<bool>& upscorereliable, std::vector<bool>& downscorereliable,
    const std::vector<HighsInt>& upnodes, const std::vector<HighsInt>& downnodes,
    double feasibility, double& minScore, bool final_selection) {
  std::vector<HighsInt> evalqueue(fracints.size());
  std::iota(evalqueue.begin(), evalqueue.end(), 0);
  const auto numNodesUp = [&](HighsInt k) { return upnodes[k]; };
  const auto numNodesDown = [&](HighsInt k) { return downnodes[k]; };
  const auto getFeasTol = [&]() { return feasibility; };
''' + source[begin:end] + r'''
  return selectBestScore(final_selection);
}
'''


def search_root_relaxation(source):
    source = '#include "search_trace.hpp"\n' + source
    anchor = '    mipsolver.profiling_->solveCall("LP2", mipsolver.submip);\n    callstatus = lpsolver.optimizeLp();'
    return anchored(source, anchor, r'''    mipsolver.profiling_->solveCall("LP2", mipsolver.submip);
    const bool recordRoot = layer_search::trace && !layer_search::root_lp_seen &&
                            mipsolver.submip_level == 0 && std::getenv("LPIP_LAYER_ROOT_LP");
    const bool recordWarm = layer_search::trace && layer_search::root_lp_seen &&
                            !layer_search::warm_lp_seen && mipsolver.submip_level == 0 &&
                            std::getenv("LPIP_LAYER_WARM_LP");
    const char* later = std::getenv("LPIP_LAYER_SEPARATOR_ROUNDS");
    const int maxCutCalls = later ? std::max(1, std::atoi(later)) : 1;
    const bool recordCut = layer_search::trace && layer_search::cut_lp_seen < maxCutCalls &&
                           mipsolver.submip_level == 0 &&
                           lpsolver.getLp().num_row_ > mipsolver.numRow() &&
                           std::getenv("LPIP_LAYER_CUT_LP");
    if (recordRoot || recordWarm || recordCut) {
      layer_search::capture_root_lp = true;
      layer_search::root_lp_seen |= recordRoot;
      layer_search::warm_lp_seen |= recordWarm;
      layer_search::cut_lp_seen += recordCut;
      std::fprintf(layer_search::trace, "root-lp-call %d\n", recordCut ? 1 + layer_search::cut_lp_seen : int(recordWarm));
      const auto& lp = lpsolver.getLp();
      const auto& opt = lpsolver.getOptions();
      std::fprintf(layer_search::trace, "root-lp-input %d %d %d %a\n",
                   int(lp.num_col_), int(lp.num_row_), int(lp.a_matrix_.value_.size()), lp.offset_);
      std::fprintf(layer_search::trace, "root-lp-options %d %d %d %a %a %a\n",
                   int(valid_basis), int(opt.simplex_scale_strategy), int(opt.simplex_price_strategy),
                   opt.primal_feasibility_tolerance, opt.dual_feasibility_tolerance,
                   opt.dual_simplex_cost_perturbation_multiplier);
      for (HighsInt i = 0; i < lp.num_col_; ++i)
        std::fprintf(layer_search::trace, "root-lp-col %d %a %a %a\n",
                     int(i), lp.col_lower_[i], lp.col_upper_[i], lp.col_cost_[i]);
      for (HighsInt i = 0; i < lp.num_row_; ++i)
        std::fprintf(layer_search::trace, "root-lp-row %d %a %a\n",
                     int(i), lp.row_lower_[i], lp.row_upper_[i]);
      for (HighsInt j = 0; j < lp.num_col_; ++j)
        for (HighsInt k = lp.a_matrix_.start_[j]; k < lp.a_matrix_.start_[j + 1]; ++k)
          std::fprintf(layer_search::trace, "root-lp-entry %d %d %a\n",
                       int(j), int(lp.a_matrix_.index_[k]), lp.a_matrix_.value_[k]);
    }
    if (layer_search::capture_root_lp && std::getenv("LPIP_LAYER_RENS_LIVE")) {
      const auto& basis = lpsolver.getBasis();
      std::fputs("rens-lp-basis", layer_search::trace);
      for (auto status : basis.col_status) std::fprintf(layer_search::trace, " %d", int(status));
      for (auto status : basis.row_status) std::fprintf(layer_search::trace, " %d", int(status));
      std::fputc('\n', layer_search::trace);
    }
    callstatus = lpsolver.optimizeLp();
    if (recordRoot || recordWarm || recordCut) {
      layer_search::capture_root_lp = false;
      std::fprintf(layer_search::trace, "root-lp-finish %d %d %a\n",
                   int(lpsolver.getModelStatus()), int(info.simplex_iteration_count),
                   info.objective_function_value);
      const auto& sol = lpsolver.getSolution();
      const auto& basis = lpsolver.getBasis();
      if (sol.value_valid && basis.valid)
        for (HighsInt j = 0; j < lpsolver.getLp().num_col_; ++j)
          std::fprintf(layer_search::trace, "root-lp-point %d %a %d\n",
                       int(j), sol.col_value[j], int(basis.col_status[j]));
      if (basis.valid)
        for (HighsInt i = 0; i < lpsolver.getLp().num_row_; ++i)
          std::fprintf(layer_search::trace, "root-lp-row-basis %d %d\n",
                       int(i), int(basis.row_status[i]));
    }
''')


def search_root_simplex(source):
    source = '#include "search_trace.hpp"\n' + source
    anchor = "void HEkkDual::rebuild() {"
    source = anchored(source, anchor, anchor + r'''
  if (layer_search::capture_root_lp)
    std::fprintf(layer_search::trace, "root-lp-rebuild %d %d %d\n",
                 int(ekk_instance_.iteration_count_), int(solve_phase), int(rebuild_reason));
''')
    anchor = "  // updateDual() Updates the dual values"
    return anchored(source, anchor, r'''  if (layer_search::capture_root_lp && !rebuild_reason) {
    std::fprintf(layer_search::trace, "root-lp-pivot %d %d %d %d %a %a %a %a\n",
                 int(ekk_instance_.iteration_count_), int(row_out),
                 int(variable_out), int(variable_in),
                 delta_primal, ekk_instance_.dual_edge_weight_[row_out], alpha_row, theta_dual);
    for (HighsInt i = 0; i < dualRow.workCount; ++i)
      std::fprintf(layer_search::trace, "root-lp-flip %d %d %a\n",
                   int(ekk_instance_.iteration_count_), int(dualRow.workData[i].first), dualRow.workData[i].second);
  }
''' + anchor)


def search_rounding_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    start = source.index("void HighsPrimalHeuristics::randomizedRounding(")
    end = source.index("void HighsPrimalHeuristics::shifting(", start)
    code = source[start:end]
    anchor = "  for (HighsInt i : intcols) {"
    code = anchored(code, anchor, r'''
  const bool traceRound = layer_search::trace && mipsolver.submip_level == 0
                          && std::getenv("LPIP_LAYER_ROOT_LP");
  struct RoundTrace {
    bool active;
    ~RoundTrace() {
      if (active) std::fputs("root-round-end\n", layer_search::trace);
    }
  } roundTrace{traceRound};
  if (traceRound) {
    std::fprintf(layer_search::trace, "root-round-start %zu\n", intcols.size());
    for (HighsInt i : intcols)
      std::fprintf(layer_search::trace, "root-round-rank %d %d %d %d %d\n", int(i),
                   int(mipsolver.mipdata_->uplocks[i]), int(mipsolver.mipdata_->downlocks[i]),
                   int(mipsolver.mipdata_->cliquetable.getNumImplications(i, 1)),
                   int(mipsolver.mipdata_->cliquetable.getNumImplications(i, 0)));
  }
''' + anchor)
    anchor = "    localdom.fixCol(i, intval, HighsDomain::Reason::branching());"
    code = anchored(code, anchor, r'''    const size_t first = localdom.getDomainChangeStack().size();
''' + anchor)
    first_conflict = code.index("    if (localdom.infeasible()) {", code.index(anchor))
    end_loop = code.index("\n  }\n\n  if (mipsolver.mipdata_", first_conflict)
    code = code[:first_conflict] + r'''    if (!localdom.infeasible()) localdom.propagate();
    if (traceRound) {
      const auto& changes = localdom.getDomainChangeStack();
      std::fprintf(layer_search::trace, "root-round-fix %d %a %d %zu\n", int(i), intval,
                   int(localdom.infeasible()), changes.size() - first);
      const auto& reasons = localdom.getDomainChangeReason();
      for (size_t k = first; k < changes.size(); ++k) {
        std::fprintf(layer_search::trace, "root-round-change %d %d %a\n",
                     int(changes[k].column), int(changes[k].boundtype), changes[k].boundval);
        std::fprintf(layer_search::trace, "root-round-reason %d %d\n",
                     int(reasons[k].type), int(reasons[k].index));
      }
    }
    if (localdom.infeasible()) {
      localdom.conflictAnalysis(worker.getConflictPool(),
                                worker.getGlobalDomain(),
                                worker.getPseudocost());
      return;
    }''' + code[end_loop:]
    source = source[:start] + code + source[end:]
    start = source.index("bool HighsPrimalHeuristics::linesearchRounding(")
    end = source.index("void HighsPrimalHeuristics::randomizedRounding(", start)
    code = source[start:end]
    marker = "    if (tryRoundedPoint(worker, roundedpoint, solution_source)) return true;"
    code = anchored(code, marker, r'''    if (layer_search::trace && mipsolver.submip_level == 0 &&
        solution_source == kSolutionSourceCentralRounding && std::getenv("LPIP_LAYER_ROOT_LP"))
      std::fprintf(layer_search::trace, "root-central-alpha %a\n", alpha);
''' + marker)
    source = source[:start] + code + source[end:]
    start = source.index("void HighsPrimalHeuristics::centralRounding(")
    code = source[start:]
    marker = "  if (!mipsolver.mipdata_->firstlpsol.empty())"
    code = anchored(code, marker, r'''  if (layer_search::trace && mipsolver.submip_level == 0 && std::getenv("LPIP_LAYER_ROOT_LP")) {
    std::fprintf(layer_search::trace, "root-central-rounding %zu\n",
                 mipsolver.mipdata_->analyticCenter.size());
    std::fputs("root-central-point", layer_search::trace);
    for (double x : mipsolver.mipdata_->analyticCenter)
      std::fprintf(layer_search::trace, " %a", x);
    std::fputc('\n', layer_search::trace);
  }
''' + marker)
    marker = "                       kSolutionSourceCentralRounding);\n}"
    code = anchored(code, marker, r'''                       kSolutionSourceCentralRounding);
  if (layer_search::trace && mipsolver.submip_level == 0 && std::getenv("LPIP_LAYER_ROOT_LP"))
    std::fputs("root-central-end\n", layer_search::trace);
}''')
    return search_rens_live_trace(source[:start] + code)


def search_rens_live_trace(source):
    start = source.index("void HighsPrimalHeuristics::RENS(")
    end = source.index("void HighsPrimalHeuristics::RINS(", start)
    code = source[start:end]
    marker = "  double maxfixingrate = determineTargetFixingRate(worker);"
    code = anchored(code, marker, marker + r'''
  auto* rens = std::getenv("LPIP_LAYER_RENS_LIVE") ? layer_search::trace : nullptr;
  if (rens) {
    std::fprintf(rens, "rens-start %d %d %d %a\n", int(mipsolver.submip_level),
                 int(heurlp.getLp().num_col_), int(heurlp.getLp().num_row_), maxfixingrate);
    std::fputs("rens-order", rens);
    for (HighsInt j : intcols) std::fprintf(rens, " %d", int(j));
    std::fputc('\n', rens);
  }''')
    marker = '    // printf("evaluating node\\n");\n    heur.evaluateNode();'
    code = anchored(code, marker, r'''
    if (rens) layer_search::capture_root_lp = true;
    heur.evaluateNode();
    if (rens) {
      layer_search::capture_root_lp = false;
      std::fprintf(rens, "rens-eval %d %d %a %lld\n", int(heur.getCurrentDepth()),
                   int(heur.currentNodePruned()), neighbourhood.getFixingRate(),
                   (long long)heurlp.getNumLpIterations());
      std::fputs("rens-point", rens);
      for (double x : heurlp.getSolution().col_value) std::fprintf(rens, " %a", x);
      std::fputc('\n', rens);
      std::fputs("rens-domain", rens);
      for (HighsInt j = 0; j < mipsolver.numCol(); ++j)
        std::fprintf(rens, " %a %a", localdom.col_lower_[j], localdom.col_upper_[j]);
      std::fputc('\n', rens);
    }''')
    for marker, side, value in (
        ("        heur.branchUpwards(i, downval, downval - 0.5);", 0, "downval"),
        ("        heur.branchDownwards(i, upval, upval + 0.5);", 1, "upval"),
    ):
        following = marker + "\n        localdom.propagate();"
        code = anchored(code, following, fr'''
        const auto first = localdom.getDomainChangeStack().size();
{following}
        if (rens) {{
          const auto& changes = localdom.getDomainChangeStack();
          std::fprintf(rens, "rens-interval %d {side} %a %d %zu\n",
                       int(i), {value}, int(localdom.infeasible()), changes.size() - first);
          for (size_t k = first; k < changes.size(); ++k) {{
            const auto& c = changes[k];
            std::fprintf(rens, "rens-bound %d %d %a\n",
                         int(c.column), int(c.boundtype), c.boundval);
            if (std::getenv("LPIP_LAYER_RENS_REASONS")) {{
              const auto& reason = localdom.getDomainChangeReason()[k];
              std::fprintf(rens, "rens-bound-reason %d %d\n",
                           int(reason.type), int(reason.index));
            }}
          }}
        }}''')
    marker = "    if (subMipShouldRetry(worker, heur, fixingrate, maxfixingrate, targetdepth))\n      goto retry;"
    code = anchored(code, marker, r'''    if (subMipShouldRetry(worker, heur, fixingrate, maxfixingrate, targetdepth)) {
      if (rens)
        std::fprintf(rens, "rens-retry %d %a\n", int(targetdepth), maxfixingrate);
      goto retry;
    }''')
    source = source[:start] + code + source[end:]
    marker = "  submipsolver.run();"
    source = anchored(source, marker, r'''
  if (mipsolver.submip_level == 0) ++layer_search::top_level_submips;
  if (auto* file = std::getenv("LPIP_LAYER_RENS_LIVE") ? layer_search::trace : nullptr) {
    std::fprintf(file, "submip-launch %d %d %d %a %d %d %d %a\n",
                 int(mipsolver.submip_level + 1), int(submip.num_col_),
                 int(submip.num_row_), fixingRate, int(maxleaves), int(maxnodes),
                 int(stallnodes), submipoptions.objective_bound);
    if (mipsolver.submip_level == 0) {
      for (HighsInt j = 0; j < submip.num_col_; ++j) {
        std::fprintf(file, "submip-col %d %a %a %a %d %d\n",
                     int(j), submip.col_lower_[j], submip.col_upper_[j], submip.col_cost_[j],
                     int(submip.integrality_[j]), int(basis.col_status[j]));
      }
      for (HighsInt i = 0; i < submip.num_row_; ++i)
        std::fprintf(file, "submip-row %d %a %a %d\n",
                     int(i), submip.row_lower_[i], submip.row_upper_[i], int(basis.row_status[i]));
      for (HighsInt j = 0; j < submip.num_col_; ++j)
        for (HighsInt k = submip.a_matrix_.start_[j]; k < submip.a_matrix_.start_[j + 1]; ++k)
          std::fprintf(file, "submip-entry %d %d %a\n", int(j),
                       int(submip.a_matrix_.index_[k]), submip.a_matrix_.value_[k]);
      std::fputs("submip-launch-end\n", file);
      for (const auto& alias : mipsolver.mipdata_->cliquetable.getSubstitutions())
        std::fprintf(file, "submip-alias %d %d %d %d\n", int(alias.substcol),
                     int(alias.replace.col), alias.replace.val ? 1 : -1,
                     alias.replace.val ? 0 : 1);
      std::fputs("submip-alias-end\n", file);
    }
  }
''' + marker)
    return anchored(source, marker, marker + r'''
  if (mipsolver.submip_level == 0 && layer_search::trace &&
      std::getenv("LPIP_LAYER_RENS_LIVE")) {
    const char* status = submipsolver.modelstatus_ == HighsModelStatus::kInfeasible
                             ? "infeasible" : "other";
    std::fprintf(layer_search::trace, "submip-result 1 %s %lld\n",
                 status, (long long)submipsolver.node_count_);
  }''')


def search_conflict_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "  conflictEntries_[i++] = domain.flip(reconvergenceDomchg);"
    source = anchored(source, marker, marker + r'''
  if (layer_search::trace && std::getenv("LPIP_LAYER_ROOT_LP")) {
    auto emit = [&](const HighsDomainChange& change) {
      std::fprintf(layer_search::trace, " %d %d %a", int(change.column),
                   int(change.boundtype), change.boundval);
    };
    std::fprintf(layer_search::trace, "search-reconvergence %d %d",
                 int(conflictIndex), int(conflictLen));
    emit(conflictEntries_[start]);
    for (const auto& reason : reconvergenceFrontier) emit(reason.domchg);
    std::fputc('\n', layer_search::trace);
  }
''')
    marker = "  HighsInt conflictLen = reasonSideFrontier.size();"
    return anchored(source, marker, r'''  if (layer_search::trace && std::getenv("LPIP_LAYER_ROOT_LP")) {
    std::fprintf(layer_search::trace, "search-conflict %zu", reasonSideFrontier.size());
    for (const auto& reason : reasonSideFrontier)
      std::fprintf(layer_search::trace, " %d %d %a", int(reason.domchg.column),
                   int(reason.domchg.boundtype), reason.domchg.boundval);
    std::fputc('\n', layer_search::trace);
  }
''' + marker)


def search_clique_cuts_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    start = source.index("void HighsCliqueTable::separateCliques(const HighsMipSolver&")
    end = source.index("std::vector<std::vector<HighsCliqueTable::CliqueVar>>", start)
    before, source, after = source[:start], source[start:end], source[end:]
    marker = "  bronKerboschRecurse(data, data.P.size(), nullptr, 0);"
    source = anchored(source, marker, r'''  const bool traceClique = layer_search::trace && mipsolver.submip_level == 0 &&
                           std::getenv("LPIP_LAYER_ROOT_LP");
  if (traceClique) {
    std::fprintf(layer_search::trace, "root-clique-input %zu %zu %lld %lld\n",
                 data.P.size(), data.Z.size(), (long long)data.maxNeighbourhoodQueries,
                 (long long)localNumNeighbourhoodQueries);
    if (std::getenv("LPIP_LAYER_CLIQUE_GRAPH"))
      for (const auto& entry : cliques) {
        if (entry.start < 0 || entry.end <= entry.start) continue;
        std::fprintf(layer_search::trace, "root-clique-edge");
        for (HighsInt j = entry.start; j < entry.end; ++j)
          std::fprintf(layer_search::trace, " %d", int(cliqueentries[j].index()));
        std::fputc('\n', layer_search::trace);
      }
  }
''' + marker + r'''
  if (traceClique) {
    std::fprintf(layer_search::trace, "root-clique-search %d %lld %zu\n",
                 int(data.ncalls), (long long)data.numNeighbourhoodQueries, data.cliques.size());
  }
''')
    marker = "  localNumNeighbourhoodQueries += data.numNeighbourhoodQueries;"
    source = anchored(source, marker, r'''  if (traceClique)
    std::fprintf(layer_search::trace, "root-clique-queries %lld\n",
                 (long long)data.numNeighbourhoodQueries);
''' + marker)
    marker = '''    cutpool.addCut(mipsolver, inds.data(), vals.data(), inds.size(), rhs, true,
                   false, false);'''
    return before + anchored(source, marker, r'''    const HighsInt added = cutpool.addCut(mipsolver, inds.data(), vals.data(), inds.size(),
                                             rhs, true, false, false);
    if (layer_search::trace && mipsolver.submip_level == 0 && std::getenv("LPIP_LAYER_ROOT_LP")) {
      std::fprintf(layer_search::trace, "root-clique-cut %a %d", rhs, int(added >= 0));
      for (size_t k = 0; k < inds.size(); ++k)
        std::fprintf(layer_search::trace, " %d %a", int(inds[k]), vals[k]);
      std::fputc('\n', layer_search::trace);
    }
''') + after


def search_separation_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "  auto propagateAndResolve = [&]() {"
    source = anchored(source, marker, r'''  const bool traceRoot = layer_search::trace && lp->getMipSolver().submip_level == 0
                         && std::getenv("LPIP_LAYER_ROOT_LP");
  auto report = [&](const char* label) {
    if (traceRoot) std::fprintf(layer_search::trace, "root-separation %s %d %d\n",
                               label, int(mipworker_.getCutPool().getNumCuts()),
                               int(propdomain.getChangedCols().size()));
  };
  report("start");
  if (traceRoot)
    for (const auto& fractional : lp->getFractionalIntegers())
      std::fprintf(layer_search::trace, "root-fractional %d %a\n", int(fractional.first), fractional.second);
''' + marker)
    for label, marker in (
        ("implications", "    lp->getMipSolver().profiling_->stop(implBoundClock);"),
        ("cliques", "    lp->getMipSolver().profiling_->stop(cliqueClock);"),
        ("separator", "    separator->run(*lp, lpAggregator, transLp, mipworker_.getCutPool());"),
        ("selected", "  if (cutset.numCuts() > 0) {"),
        ("end", "  return ncuts;"),
    ):
        if label == "selected":
            source = anchored(source, marker, r'''  if (traceRoot) {
    std::fprintf(layer_search::trace, "root-cuts-selected %d\n", int(cutset.numCuts()));
    for (HighsInt j = 0; j < cutset.numCuts(); ++j) {
      std::fprintf(layer_search::trace, "root-cut-selected %d %a",
                   int(cutset.cutindices[j]), cutset.upper_[j]);
      for (HighsInt i = cutset.ARstart_[j]; i != cutset.ARstart_[j + 1]; ++i)
        std::fprintf(layer_search::trace, " %d %a", int(cutset.ARindex_[i]), cutset.ARvalue_[i]);
      std::fputc('\n', layer_search::trace);
    }
  }
''' + marker)
        elif label == "end":
            source = anchored(source, marker, '  report("end");\n' + marker)
        else:
            source = anchored(source, marker, marker + f'\n  report("{label}");')
    return source


def search_tableau_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "  HVector rowEpBuffer;"
    source = anchored(source, marker, r'''  const bool traceTableau = layer_search::trace && mip.submip_level == 0
                             && getNumCalls() <= (std::getenv("LPIP_LAYER_SEPARATOR_ROUNDS")
                                 ? std::atoi(std::getenv("LPIP_LAYER_SEPARATOR_ROUNDS")) : 1)
                             && std::getenv("LPIP_LAYER_ROOT_LP");
  if (traceTableau && getNumCalls() > 1) {
    std::fprintf(layer_search::trace, "root-next-separators\n");
    for (HighsInt i = mip.numRow(); i < numRow; ++i)
      std::fprintf(layer_search::trace, "root-cut-row %d %d %a %a\n", int(i),
                   int(lpRelaxation.isRowIntegral(i)), lpRelaxation.slackLower(i, transLp.getGlobaldom()),
                   lpRelaxation.slackUpper(i, transLp.getGlobaldom()));
  }
  if (traceTableau)
    for (const auto& frac : fractionalBasisvars)
      std::fprintf(layer_search::trace, "root-tableau-selected %d %d %a\n",
                   int(frac.basisIndex), int(basisinds[frac.basisIndex]), frac.fractionality);
''' + marker)
    marker = "  double bestScore = -1.0;"
    source = anchored(source, marker, r'''  if (traceTableau)
    for (const auto& frac : fractionalBasisvars)
      std::fprintf(layer_search::trace, "root-tableau-ranked %d %d %a %zu\n",
                   int(frac.basisIndex), int(basisinds[frac.basisIndex]), frac.score, frac.row_ep.size());
''' + marker)
    marker = "    lpAggregator.getCurrentAggregation(baseRowInds, baseRowVals, false);"
    source = anchored(source, marker, marker + r'''
    if (traceTableau) {
      std::fprintf(layer_search::trace, "root-tableau-aggregate %d", int(fracvar.basisIndex));
      for (size_t i = 0; i < baseRowInds.size(); ++i)
        std::fprintf(layer_search::trace, " %d %a", int(baseRowInds[i]), baseRowVals[i]);
      std::fputc('\n', layer_search::trace);
    }
''')
    marker = "    double rhs = 0;"
    source = anchored(source, marker, r'''    auto traceCut = [&](int sign, HighsInt before, double rhs) {
      layer_search::tableau_row = -1;
      if (!traceTableau || cutpool.getNumCuts() == before) return;
      std::fprintf(layer_search::trace, "root-tableau-cut %d %d %a",
                   int(fracvar.basisIndex), int(sign), rhs);
      for (size_t i = 0; i < baseRowInds.size(); ++i)
        std::fprintf(layer_search::trace, " %d %a", int(baseRowInds[i]), baseRowVals[i]);
      std::fputc('\n', layer_search::trace);
    };
    HighsInt before = cutpool.getNumCuts();
    if (traceTableau) layer_search::tableau_row = fracvar.basisIndex;
    layer_search::tableau_sign = 1;
''' + marker)
    marker = "    lpAggregator.getCurrentAggregation(baseRowInds, baseRowVals, true);"
    source = anchored(source, marker, r'''    traceCut(1, before, rhs);
    if (traceTableau) layer_search::tableau_row = fracvar.basisIndex;
    layer_search::tableau_sign = -1;
    before = cutpool.getNumCuts();
''' + marker)
    return anchored(source, "    lpAggregator.clear();\n    if (bestScore", r'''    traceCut(-1, before, rhs);
    lpAggregator.clear();
    if (bestScore''').replace(
        "    if (transLp.getGlobaldom().infeasible()) break;",
        "    if (transLp.getGlobaldom().infeasible()) { layer_search::tableau_row = -1; break; }")


def search_cut_generation_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "    bool scaleSmallestValToOne = true;"
    source = anchored(source, marker, r'''    if (layer_search::tableau_row >= 0)
      if (auto* file = layer_search::trace) {
        std::fprintf(file, "root-tableau-postscale %d %d %a %a",
                     int(layer_search::tableau_row), layer_search::tableau_sign, intscale, double(rhs));
        for (HighsInt i = 0; i < rowlen; ++i)
          std::fprintf(file, " %d %a", int(inds[i]), vals[i]);
        std::fputc('\n', file);
      }
''' + marker)
    start = source.index("bool HighsCutGeneration::generateCut(")
    end = source.index("bool HighsCutGeneration::generateConflict(", start)
    marker = "  rowlen = inds_.size();\n  this->inds = inds_.data();"
    body = anchored(source[start:end], marker, r'''  if (layer_search::tableau_row >= 0 || layer_search::path_row >= 0)
    if (auto* file = layer_search::trace) {
      const bool path = layer_search::path_row >= 0;
      std::fprintf(file, "%s %d %d %a %d",
                   path ? "root-path-transformed" : "root-tableau-transformed",
                   int(path ? layer_search::path_row : layer_search::tableau_row),
                   path ? layer_search::path_sign : layer_search::tableau_sign, rhs_, int(intsPositive));
      for (size_t i = 0; i < inds_.size(); ++i)
        std::fprintf(file, " %d %a %a %a", int(inds_[i]), vals_[i], upper[i], solval[i]);
      std::fputc('\n', file);
    }
''' + marker)
    marker = "  // try to generate a cut"
    body = anchored(body, marker, r'''  if (layer_search::tableau_row >= 0 || layer_search::path_row >= 0)
    if (auto* file = layer_search::trace) {
      const bool path = layer_search::path_row >= 0;
      std::fprintf(file, "%s %d %d %a %d %d %d",
                   path ? "root-path-preprocessed" : "root-tableau-preprocessed",
                   int(path ? layer_search::path_row : layer_search::tableau_row),
                   path ? layer_search::path_sign : layer_search::tableau_sign, double(rhs),
                   int(hasUnboundedInts), int(hasGeneralInts), int(hasContinuous));
      for (HighsInt i = 0; i < rowlen; ++i)
        std::fprintf(file, " %d %a %a %a", int(inds[i]), vals[i], upper[i], solval[i]);
      std::fputc('\n', file);
    }
''' + marker)
    source = source[:start] + body + source[end:]
    marker = "  // use cmir if there are unbounded integer variables"
    source = anchored(source, marker, r'''  auto tracePathFamily = [&](const char* family) {
    if (layer_search::path_row >= 0)
      std::fprintf(layer_search::trace, "root-path-family %d %d %s %d %d %d\n",
                   int(layer_search::path_row), layer_search::path_sign, family,
                   int(hasUnboundedInts), int(hasGeneralInts), int(hasContinuous));
  };
  if (hasUnboundedInts) tracePathFamily("unbounded");
''' + marker)
    marker = "    // take the cmir cut as it is better"
    source = anchored(source, marker, r'''    if (layer_search::tableau_row >= 0)
      std::fprintf(layer_search::trace, "root-tableau-family %d %d cmir\n",
                   int(layer_search::tableau_row), layer_search::tableau_sign);
    tracePathFamily("cmir");
''' + marker)
    marker = "    // take the previous lifted cut as cmir could not improve"
    source = anchored(source, marker, r'''    if (layer_search::tableau_row >= 0)
      std::fprintf(layer_search::trace, "root-tableau-family %d %d cover\n",
                   int(layer_search::tableau_row), layer_search::tableau_sign);
    tracePathFamily("cover");
''' + marker)
    marker = "  // remove the complementation if exists"
    return anchored(source, marker, r'''  if (layer_search::tableau_row >= 0 || layer_search::path_row >= 0)
    if (auto* file = layer_search::trace) {
      const bool path = layer_search::path_row >= 0;
      std::fprintf(file, "%s %d %d %a",
                   path ? "root-path-lifted" : "root-tableau-lifted",
                   int(path ? layer_search::path_row : layer_search::tableau_row),
                   path ? layer_search::path_sign : layer_search::tableau_sign, double(rhs));
      for (HighsInt i = 0; i < rowlen; ++i)
        std::fprintf(file, " %d %a", int(inds[i]), vals[i]);
      std::fputc('\n', file);
    }
''' + marker)


def search_transformed_lp_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "    // check if all integer-constrained variables have positive coefficients"
    return anchored(source, marker, r'''    if (layer_search::tableau_row >= 0)
      if (auto* file = layer_search::trace)
        std::fprintf(file, "root-tableau-bound %d %d %d %d %d %a %a %a %a %a %a %a\n",
                     int(layer_search::tableau_row), layer_search::tableau_sign,
                     int(col), int(lprelaxation.isColIntegral(col)), int(boundTypes[col]),
                     lb, ub, lprelaxation.solutionValue(col),
                     simpleLbDist[col], simpleUbDist[col], lbDist[col], ubDist[col]);
''' + marker)


def search_path_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "  std::vector<RowType> rowtype;"
    source = anchored(source, marker, r'''  const bool tracePath = layer_search::trace && mip.submip_level == 0
                           && getNumCalls() <= (std::getenv("LPIP_LAYER_SEPARATOR_ROUNDS")
                                 ? std::atoi(std::getenv("LPIP_LAYER_SEPARATOR_ROUNDS")) : 1)
                             && std::getenv("LPIP_LAYER_ROOT_LP");
''' + marker)
    marker = "        // generate cut\n"
    source = anchored(source, marker, r'''        auto traceCut = [&](int sign, double rhs) {
          if (!tracePath) return;
          std::fprintf(layer_search::trace, "root-path-cut %d %d %a",
                       int(i), sign, rhs);
          for (size_t j = 0; j < baseRowInds.size(); ++j)
            std::fprintf(layer_search::trace, " %d %a", int(baseRowInds[j]), baseRowVals[j]);
          std::fputc('\n', layer_search::trace);
        };
        if (tracePath) {
          std::fprintf(layer_search::trace, "root-path-aggregate %d %a %d",
                       int(i), scales[s], int(currPathLen));
          for (size_t j = 0; j < baseRowInds.size(); ++j)
            std::fprintf(layer_search::trace, " %d %a", int(baseRowInds[j]), baseRowVals[j]);
          std::fputc('\n', layer_search::trace);
        }
''' + marker)
    marker = "        success = cutGen.generateCut(transLp, baseRowInds, baseRowVals, rhs);"
    source = anchored(source, marker, r'''        if (tracePath) layer_search::path_row = i;
        layer_search::path_sign = 1;
''' + marker + r'''
        layer_search::path_row = -1;
        if (success) traceCut(1, rhs);
''')
    marker = "        success |= cutGen.generateCut(transLp, baseRowInds, baseRowVals, rhs);"
    return anchored(source, marker, r'''        if (tracePath) layer_search::path_row = i;
        layer_search::path_sign = -1;
        const bool reversed = cutGen.generateCut(transLp, baseRowInds, baseRowVals, rhs);
        layer_search::path_row = -1;
        if (reversed) traceCut(-1, rhs);
        success |= reversed;''')


def search_modk_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "  std::vector<HighsBool> skipRow(lp.num_row_);"
    source = anchored(source, marker, r'''  const bool traceModk = layer_search::trace && mipsolver.submip_level == 0
                           && getNumCalls() <= (std::getenv("LPIP_LAYER_SEPARATOR_ROUNDS")
                                 ? std::atoi(std::getenv("LPIP_LAYER_SEPARATOR_ROUNDS")) : 1)
                             && std::getenv("LPIP_LAYER_ROOT_LP");
''' + marker)
    marker = "    integralScales.emplace_back(row, intscale);"
    source = anchored(source, marker, marker + r'''
    if (traceModk) {
      const size_t n = intSystemStart.size();
      std::fprintf(layer_search::trace, "root-modk-equation %d %a", int(row), intscale);
      for (HighsInt i = intSystemStart[n - 2]; i != intSystemStart[n - 1]; ++i)
        std::fprintf(layer_search::trace, " %d %lld", int(intSystemIndex[i]),
                     (long long)intSystemValue[i]);
      std::fputc('\n', layer_search::trace);
    }
''')
    marker = "    if (!usedWeights.insert(weights)) return;"
    source = anchored(source, marker, marker + r'''
    if (traceModk) {
      std::fprintf(layer_search::trace, "root-modk-weight %d", int(k));
      for (const auto& weight : weights)
        std::fprintf(layer_search::trace, " %d %d",
                     int(integralScales[weight.index].first), int(weight.weight));
      std::fputc('\n', layer_search::trace);
    }
''')
    marker = "    lpAggregator.getCurrentAggregation(inds, vals, false);"
    start = source.index(marker)
    head, body = source[:start], source[start:]
    marker = "    cutGen.generateCut(transLp, inds, vals, rhs, true);"
    capture = r'''    if (cutGen.generateCut(transLp, inds, vals, rhs, true) && traceModk) {
      std::fprintf(layer_search::trace, "root-modk-cut %d SIGN %a", int(k), rhs);
      for (size_t j = 0; j < inds.size(); ++j)
        std::fprintf(layer_search::trace, " %d %a", int(inds[j]), vals[j]);
      std::fputc('\n', layer_search::trace);
    }'''
    first, middle, last = body.split(marker)
    return head + first + capture.replace("SIGN", "1") + middle + capture.replace("SIGN", "-1") + last


def search_ipx_iterate_trace(source):
    source = '#include <cstdio>\n#include <cstdlib>\n' + source
    marker = "void IPM::PrintOutput() {"
    return anchored(source, marker, marker + r'''
    if (const char* path = std::getenv("LPIP_LAYER_IPX_STATE")) {
        if (auto* file = std::fopen(path, "a")) {
            const auto& model = iterate_->model();
            std::fprintf(file, "iterate %d %d %d %d %d %a %a %a\n",
                         int(info_->iter), int(model.cols()), int(model.rows()),
                         int(model.dualized()), int(info_->kktiter1),
                         iterate_->presidual(), iterate_->dresidual(), iterate_->mu());
            auto emit = [&](const char* name, const Vector& values) {
                std::fprintf(file, "%s", name);
                for (double x : values) std::fprintf(file, " %a", x);
                std::fputc('\n', file);
            };
            if (info_->iter == 0) {
                const auto& matrix = model.AI();
                std::fprintf(file, "matrix %d\n", int(matrix.end(model.cols() + model.rows() - 1)));
                for (Int j = 0; j < model.cols() + model.rows(); ++j) {
                    std::fprintf(file, "column %d", int(j));
                    for (Int p = matrix.begin(j); p < matrix.end(j); ++p)
                        std::fprintf(file, " %d %a", int(matrix.index(p)), matrix.value(p));
                    std::fputc('\n', file);
                }
                emit("b", model.b()); emit("c", model.c());
                emit("lb", model.lb()); emit("ub", model.ub());
            }
            emit("x", iterate_->x()); emit("xl", iterate_->xl()); emit("xu", iterate_->xu());
            emit("y", iterate_->y()); emit("zl", iterate_->zl()); emit("zu", iterate_->zu());
            std::fprintf(file, "work %d %d %d %d\n", int(info_->kktiter2),
                         int(kkt_->basis_changes()), int(info_->primal_dropped),
                         int(info_->dual_dropped));
            std::fclose(file);
        }
    }
''')


def search_ipx_phase_trace(source):
    source = '#include <cstdio>\n#include <cstdlib>\n' + source
    for method, label, indent in (
        ("RunInitialIPM(ipm)", "diagonal", "        "),
        ("BuildStartingBasis()", "basis", "    "),
        ("RunMainIPM(ipm)", "preconditioned", "    "),
    ):
        marker = f"\n{indent}{method};"
        trace = f'''
    if (const char* path = std::getenv("LPIP_LAYER_IPX_STATE"))
        if (auto* file = std::fopen(path, "a")) {{
            std::fprintf(file, "phase {label} %d %d %d %d\\n",
                         int(info_.iter), int(info_.status_ipm),
                         int(info_.centring_tried), int(info_.centring_success));
            std::fclose(file);
        }}'''
        if len(indent) > 4:
            trace = "\n" + "\n".join("    " + line for line in trace.splitlines()[1:])
        source = anchored(source, marker, marker + trace)
    return source


def search_ipx_basis_trace(source):
    source = '#include <cstdio>\n#include <cstdlib>\n' + source
    marker = "    CrashFactorize(&num_dropped, interrupt);"
    source = anchored(source, marker, marker + r'''
    if (const char* path = std::getenv("LPIP_LAYER_IPX_STATE"))
        if (auto* file = std::fopen(path, "a")) {
            std::fprintf(file, "crash-dropped %d\n", int(num_dropped));
            std::fputs("crash-guess", file);
            for (Int j : cols_guessed) std::fprintf(file, " %d", int(j));
            std::fputc('\n', file);
            std::fputs("crash-repaired", file);
            for (Int j : basis_) std::fprintf(file, " %d", int(j));
            std::fputc('\n', file);
            std::fclose(file);
        }
''')
    marker = "    PivotFixedVariablesOutOfBasis(colscale, info);"
    return anchored(source, marker, marker + r'''
    if (const char* path = std::getenv("LPIP_LAYER_IPX_STATE"))
        if (auto* file = std::fopen(path, "a")) {
            std::fprintf(file, "crash-dependencies %d %d\n",
                         int(info->dependent_cols), int(info->dependent_rows));
            std::fputs("crash-final", file);
            for (Int j : basis_) std::fprintf(file, " %d", int(j));
            std::fputc('\n', file);
            std::fclose(file);
        }
''')


def search_ipx_kkt_trace(source):
    source = '#include <cstdio>\n#include <cstdlib>\n' + source
    marker = "    factorized_ = true;"
    source = anchored(source, marker, marker + r'''
    if (info->kktiter2 == 0)
        if (const char* path = std::getenv("LPIP_LAYER_IPX_STATE"))
            if (auto* file = std::fopen(path, "a")) {
                std::fputs("basis-first", file);
                for (Int p = 0; p < m; ++p) std::fprintf(file, " %d", int(basis_[p]));
                std::fputc('\n', file);
                std::fclose(file);
            }
''')
    marker = "    // Compute work = inverse(B')*v, where v[p] = a[basis[p]] if variable"
    source = anchored(source, marker, r'''    auto* tape = std::getenv("LPIP_LAYER_IPX_KKT");
    auto* file = tape ? std::fopen(tape, "a") : nullptr;
    auto emit = [&](const char* key, const Vector& values) {
        if (!file) return;
        std::fprintf(file, "%s", key);
        for (double x : values) std::fprintf(file, " %a", x);
        std::fputc('\n', file);
    };
    if (file) {
        std::fprintf(file, "solve %d %d %a\n", int(info->iter), int(iter_), tol);
        std::fputs("basic", file);
        for (Int p = 0; p < m; ++p) std::fprintf(file, " %d", int(basis_[p]));
        std::fputc('\n', file);
        emit("scale", colscale_); emit("a", a); emit("b", b);
    }

''' + marker)
    marker = "        x[basis_[p]] = work[p];"
    return anchored(source, marker, marker + r'''
    if (file) {
        emit("x", x); emit("y", y);
        std::fprintf(file, "done %d %d\n", int(info->errflag), int(iter_));
        std::fclose(file);
    }
''')


def search_root_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    anchor = "    analyticCenter = sol;"
    source = anchored(source, anchor, anchor + r'''
    if (layer_search::trace && mipsolver.submip_level == 0 && std::getenv("LPIP_LAYER_ROOT_LP"))
      std::fprintf(layer_search::trace, "root-center-solve %d %d %d %zu\n",
                   int(analyticCenterStatus), int(ipm.getInfo().centring_status),
                   int(ipm.getInfo().ipm_iteration_count), analyticCenter.size());''')
    source = anchored(source, "  presolve_status = presolve.getPresolveStatus();", r'''  presolve_status = presolve.getPresolveStatus();
  if (auto* file = layer_search::trace)
    std::fprintf(file, "presolve %d %d %d %d %d %d %d %zu\n",
                 int(mipsolver.submip_level), int(numRestarts), int(presolve_status),
                 int(mipsolver.orig_model_->num_col_), int(mipsolver.orig_model_->num_row_),
                 int(mipsolver.numCol()), int(mipsolver.numRow()), postSolveStack.numReductions());''')
    marker = ("  profiling->start(kMipClockEvaluateRootLp);\n"
              "  HighsLpRelaxation::Status status = evaluateRootLp(worker);")
    source = anchored(source, marker, r'''  if (const char* path = std::getenv("LPIP_LAYER_THIRD_CHILD_LP")) {
    if (mipsolver.submip_level == 1 && layer_search::top_level_submips == 3 && numRestarts == 0) {
      if (auto* output = std::fopen(path, "wx")) {
        const auto& lp = getLp().getLp();
        const auto& basis = getLp().getLpSolver().getBasis();
        std::fprintf(output, "%d %d\n", int(lp.num_col_), int(lp.num_row_));
        for (HighsInt j = 0; j < lp.num_col_; ++j)
          std::fprintf(output, "%.17g %.17g %.17g %d\n", lp.col_cost_[j], lp.col_lower_[j],
                       lp.col_upper_[j], int(mipsolver.model_->integrality_[j]));
        for (HighsInt i = 0; i < lp.num_row_; ++i)
          std::fprintf(output, "%.17g %.17g\n", lp.row_lower_[i], lp.row_upper_[i]);
        for (HighsInt j = 0; j < lp.num_col_; ++j) {
          std::fprintf(output, "%d", int(lp.a_matrix_.start_[j + 1] - lp.a_matrix_.start_[j]));
          for (HighsInt p = lp.a_matrix_.start_[j]; p < lp.a_matrix_.start_[j + 1]; ++p)
            std::fprintf(output, " %d %.17g", int(lp.a_matrix_.index_[p]), lp.a_matrix_.value_[p]);
          std::fputc('\n', output);
        }
        if (basis.valid) {
          for (const auto status : basis.col_status) std::fprintf(output, "%d ", int(status));
          for (const auto status : basis.row_status) std::fprintf(output, "%d ", int(status));
          std::fputc('\n', output);
        }
        std::fclose(output);
      }
    }
  }
''' + marker)
    return anchored(source, "  firstlpsolobj = getLp().getObjective();", r'''  firstlpsolobj = getLp().getObjective();
  if (auto* file = layer_search::trace)
    std::fprintf(file, "root %d %d %d %d %a %lld\n", int(mipsolver.submip_level),
                 int(numRestarts), int(mipsolver.numCol()), int(mipsolver.numRow()),
                 firstlpsolobj, (long long)getLp().getNumLpIterations());
  if (mipsolver.submip_level == 1 && layer_search::top_level_submips == 3 &&
      numRestarts == 0 && layer_search::trace && std::getenv("LPIP_LAYER_THIRD_CHILD_LP")) {
    std::fputs("child-root-lp-point", layer_search::trace);
    for (double value : firstlpsol) std::fprintf(layer_search::trace, " %a", value);
    std::fputc('\n', layer_search::trace);
  }''')


def search_child_aggregator_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "  dualImpliedFreeGetRhsAndRowType(row, rhs, rowType, relaxRowDualBounds);"
    return anchored(source, marker, marker + r'''
  if (layer_search::trace && std::getenv("LPIP_LAYER_RENS_LIVE") && mipsolver &&
      mipsolver->submip_level == 1 && layer_search::top_level_submips == 1) {
    auto* file = layer_search::trace;
    std::fprintf(file, "child-aggregate %d %d %a %d %d %d",
                 int(postsolve_stack.getOrigRowIndex(row)), int(postsolve_stack.getOrigColIndex(col)),
                 rhs, int(rowType), int(rowsize[row]), int(colsize[col]));
    for (const auto& nz : getStoredRow())
      std::fprintf(file, " %d %a", int(postsolve_stack.getOrigColIndex(nz.index())), nz.value());
    std::fputc('\n', file);
  }''')


def search_strengthen_trace(source):
    source = '#include "search_trace.hpp"\n#include <memory>\n' + source
    marker = "  num_strengthened = 0;"
    source = anchored(source, marker, marker + r'''
  const char* path = std::getenv("LPIP_LAYER_STRENGTHEN_ORDER");
  const char* child = std::getenv("LPIP_LAYER_PRESOLVE_CHILD_INDEX");
  const bool capture = path && child && mipsolver && mipsolver->submip_level == 1 &&
                       layer_search::top_level_submips == std::atoi(child);
  auto close_trace = [](FILE* file) { std::fclose(file); };
  std::unique_ptr<FILE, decltype(close_trace)> trace(
      capture ? std::fopen(path, "wx") : nullptr, close_trace);
  std::vector<HighsInt> traversal;''')
    source = anchored(source, "    stack.push_back(rowroot[row]);",
                      "    traversal.clear();\n    stack.push_back(rowroot[row]);")
    marker = "      HighsInt col = Acol[pos];"
    source = anchored(source, marker, marker + r'''
      if (trace) traversal.push_back(postsolve_stack.getOrigColIndex(col));''')
    marker = "    // maxviolation <= 0 implies that the constraint is redundant:"
    return anchored(source, marker, r'''    if (trace) {
      std::fprintf(trace.get(), "%d", int(postsolve_stack.getOrigRowIndex(row)));
      for (HighsInt col : traversal) std::fprintf(trace.get(), " %d", int(col));
      std::fputc('\n', trace.get());
    }

''' + marker)


def search_enumeration_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    marker = "  HPRESOLVE_CHECKED_CALL(prepareProbing(postsolve_stack, firstCall));"
    source = anchored(source, marker, marker + r'''
  if (layer_search::trace && mipsolver->submip_level == 1 &&
      std::getenv("LPIP_LAYER_RENS_LIVE")) {
    std::fprintf(layer_search::trace, "child-enumeration-prepared %d %d %d %d %zu\n",
                 int(layer_search::top_level_submips), int(model->num_col_ - numDeletedCols),
                 int(model->num_row_ - numDeletedRows), int(numNonzeros()),
                 postsolve_stack.numReductions());
  }''')
    marker = "  removeSimilarRows(rows);"
    source = anchored(source, marker, marker + r'''
  bool captureEnumeration = false;
  if (const char* path = std::getenv("LPIP_LAYER_ENUMERATION_ORDER")) {
    if (mipsolver->submip_level == 1 && layer_search::top_level_submips == 3) {
      if (auto* output = std::fopen(path, "wx")) {
        captureEnumeration = true;
        for (const auto& candidate : rows)
          std::fprintf(output, "%d\n", int(postsolve_stack.getOrigRowIndex(candidate.row)));
        std::fclose(output);
      }
    }
  }
  if (captureEnumeration && layer_search::trace) {
    for (HighsInt col = 0; col < model->num_col_; ++col) {
      std::fprintf(layer_search::trace, "enum-column %d %a %a %d %d %d\n",
                   int(postsolve_stack.getOrigColIndex(col)), domain.col_lower_[col],
                   domain.col_upper_[col], int(cliquetable.getNumImplications(col, false)),
                   int(cliquetable.getNumImplications(col, true)), int(numProbes[col]));
    }
    for (const auto& candidate : rows)
      std::fprintf(layer_search::trace, "enum-rank %d %a %a %d\n",
                   int(postsolve_stack.getOrigRowIndex(candidate.row)), -candidate.score,
                   -candidate.score2, int(candidate.tieBreaker));
  }''')
    marker = "    // no solutions -> infeasible"
    source = anchored(source, marker, r'''    if (captureEnumeration && layer_search::trace) {
      auto* trace = layer_search::trace;
      std::fprintf(trace, "enum-row %d %zu", int(postsolve_stack.getOrigRowIndex(row)), numVars);
      for (size_t j = 0; j < numVars; ++j)
        std::fprintf(trace, " %d", int(postsolve_stack.getOrigColIndex(vars[j])));
      std::fprintf(trace, " %zu", numSolutions);
      for (size_t sol = 0; sol < numSolutions; ++sol) {
        unsigned mask = 0;
        for (size_t j = 0; j < numVars; ++j) mask |= unsigned(solutions[j][sol]) << j;
        std::fprintf(trace, " %u", mask);
      }
      std::fputc('\n', trace);
    }
''' + marker)
    marker = "    // clear changed cols"
    return anchored(source, marker, r'''    if (captureEnumeration && layer_search::trace) {
      auto* trace = layer_search::trace;
      std::fprintf(trace, "enum-deductions %d %zu %d %zu\n",
                   int(postsolve_stack.getOrigRowIndex(row)), numChangedCols,
                   int(cliquetable.numCliques() - oldNumCliques),
                   cliquetable.getSubstitutions().size() - oldNumSubstitutions);
    }
''' + marker)


def search_presolve_trace(source):
    source = '#include "search_trace.hpp"\n' + main_presolve(source)
    start = source.index("void HPresolve::markChangedRow(")
    end = source.index("void HPresolve::markChangedCol(", start)
    body = anchored(source[start:end], "  if (!changedRowFlag[row]) {", r'''  if (!changedRowFlag[row]) {
    const char* probe = std::getenv("LPIP_LAYER_PRESOLVE_PROBE_ROW");
    if (mipsolver && mipsolver->submip_level == 0 && probe && std::abs(row - std::atoi(probe)) <= 1)
      if (auto* log = layer_sweep::rule_trace())
        std::fprintf(log, "row-enqueued %d\n", int(row));''')
    source = source[:start] + body + source[end:]
    for side in ("Upper", "Lower"):
        signature = f"void HPresolve::changeImplCol{side}("
        begin = source.index(signature)
        head = source.index("{", begin) + 1
        source = source[:head] + f'''
  if (const char* probe = std::getenv("LPIP_LAYER_PRESOLVE_PROBE_COLUMN"))
    if (mipsolver && mipsolver->submip_level == 0 && col == std::atoi(probe))
      if (auto* log = layer_sweep::rule_trace())
        std::fprintf(log, "implied-column %d %d %d %a %a %a %a\\n",
                     int(col), {int(side == "Upper")}, int(originRow),
                     implColLower[col], implColUpper[col], new{side},
                     model->col_{side.lower()}_[col]);
''' + source[head:]
    start = source.index("void HPresolve::markChangedCol(")
    end = source.index("bool HPresolve::resetSingleEquationChecked(", start)
    source = source[:start] + anchored(
        source[start:end], "  if (!changedColFlag[col]) {", r'''  if (!changedColFlag[col]) {
    if (const char* probe = std::getenv("LPIP_LAYER_PRESOLVE_PROBE_COLUMN"))
      if (mipsolver && mipsolver->submip_level == 0 &&
          mipsolver->mipdata_->postSolveStack.getOrigColIndex(col) == std::atoi(probe))
        if (auto* log = layer_sweep::rule_trace())
          std::fprintf(log, "column-enqueued %s\n", probe);
''') + source[end:]
    start = source.index("HPresolve::Result HPresolve::presolveChangedCols(")
    end = source.index("HPresolve::Result HPresolve::removeDoubletonEquations(", start)
    anchor = "    HPRESOLVE_CHECKED_CALL(colPresolve(postsolve_stack, col));"
    source = source[:start] + anchored(source[start:end], anchor, r'''
    if (const char* probe = std::getenv("LPIP_LAYER_PRESOLVE_PROBE_COLUMN"))
      if (mipsolver && mipsolver->submip_level == 0 &&
          postsolve_stack.getOrigColIndex(col) == std::atoi(probe))
        if (auto* log = layer_sweep::rule_trace())
          std::fprintf(log, "column-visit %s\n", probe);
''' + anchor) + source[end:]
    anchor = "  markColDeleted(substcol);"
    source = anchored(source, anchor, r'''  if (row == -1 && mipsolver)
    if (auto* log = layer_sweep::rule_trace())
      std::fprintf(log, "mip-substitution %d %d %a %a\n",
                   int(mipsolver->mipdata_->postSolveStack.getOrigColIndex(substcol)),
                   int(mipsolver->mipdata_->postSolveStack.getOrigColIndex(staycol)), scale, offset);
''' + anchor)
    anchor = "  postsolve_stack.linearTransform(col, scale, constant);"
    source = anchored(source, anchor, r'''  if (auto* log = layer_sweep::rule_trace())
    std::fprintf(log, "mip-transform %d %a %a\n", int(postsolve_stack.getOrigColIndex(col)), scale, constant);
''' + anchor)
    begin = source.index("HPresolve::Result HPresolve::colPresolve(")
    end = source.index("HPresolve::Result HPresolve::detectDominatedCol(", begin)
    code = anchored(source[begin:end], "    postsolve_stack.removedFixedCol(col, model->col_lower_[col],",
                    r'''    if (auto* log = layer_sweep::rule_trace()) {
      std::fprintf(log, "mip-fixed %d %a %a", int(postsolve_stack.getOrigColIndex(col)),
                   model->col_lower_[col], model->col_cost_[col]);
      for (const auto& nz : getColumnVector(col))
        std::fprintf(log, " %d %a", int(postsolve_stack.getOrigRowIndex(nz.index())), nz.value());
      std::fprintf(log, "\n");
    }
    postsolve_stack.removedFixedCol(col, model->col_lower_[col],''')
    source = source[:begin] + code + source[end:]
    begin = source.index("HPresolve::Result HPresolve::singletonRow(")
    end = source.index("HPresolve::Result HPresolve::singletonCol(", begin)
    code = anchored(source[begin:end], "    postsolve_stack.removedFixedCol(col, lb, model->col_cost_[col],", r'''    if (auto* log = layer_sweep::rule_trace()) {
      std::fprintf(log, "mip-fixed %d %a %a", int(postsolve_stack.getOrigColIndex(col)), lb, model->col_cost_[col]);
      for (const auto& nz : getColumnVector(col))
        std::fprintf(log, " %d %a", int(postsolve_stack.getOrigRowIndex(nz.index())), nz.value());
      std::fprintf(log, "\n");
    }
    postsolve_stack.removedFixedCol(col, lb, model->col_cost_[col],''')
    source = source[:begin] + code + source[end:]
    begin = source.index("HPresolve::Result HPresolve::initialRowAndColPresolve(")
    end = source.index("HPresolve::Result HPresolve::fastPresolveLoop(", begin)
    code = source[begin:end]
    anchor = "      HPRESOLVE_CHECKED_CALL(rowPresolve(postsolve_stack, row));"
    code = anchored(code, anchor, r'''      const char* first = std::getenv("LPIP_LAYER_PRESOLVE_PROBE_ROW");
      const char* depth = std::getenv("LPIP_LAYER_PRESOLVE_PROBE_DEPTH");
      FILE* row_trace = mipsolver && first && row >= std::atoi(first) &&
          row < std::atoi(first) + 16 && mipsolver->submip_level == (depth ? std::atoi(depth) : 0)
          ? layer_sweep::rule_trace() : nullptr;
      auto trace_row = [&](const char* key) {
        if (!row_trace) return;
        std::fprintf(row_trace, "%s %d %a %a %d", key, int(row),
                     model->row_lower_[row], model->row_upper_[row], int(rowsize[row]));
        if (!rowDeleted[row])
          for (const auto& nz : getRowVector(row))
            std::fprintf(row_trace, " %d %a %a %a", int(nz.index()), nz.value(),
                         model->col_lower_[nz.index()], model->col_upper_[nz.index()]);
        std::fputc('\n', row_trace);
      };
      trace_row("row-entry");
      HPRESOLVE_CHECKED_CALL(rowPresolve(postsolve_stack, row));
      trace_row("row-exit");''')
    state_writer = r'''  auto writeState = [&](const char* phase) {
    const bool rootLp = layer_search::capture_root_lp && !mipsolver;
    const char* path = std::getenv(rootLp ? "LPIP_LAYER_ROOT_PRESOLVE_STATE" : "LPIP_LAYER_PRESOLVE_STATE");
    const char* depth = std::getenv("LPIP_LAYER_PRESOLVE_STATE_DEPTH");
    const char* child = std::getenv("LPIP_LAYER_PRESOLVE_CHILD_INDEX");
    const int expected_depth = depth ? std::atoi(depth) : 0;
    const int expected_child = child ? std::atoi(child) : 1;
    if (!path || (!rootLp && (!mipsolver || mipsolver->submip_level != expected_depth ||
        mipsolver->mipdata_->numRestarts != 0 ||
        (expected_depth > 0 && layer_search::top_level_submips != expected_child)))) return;
    const std::string file = std::string(path) + "." + phase;
    auto* output = std::fopen(file.c_str(), !rootLp && expected_depth > 0 ? "wx" : "w");
    if (!output) return;
    std::fprintf(output, "model %d %d %d %a\n", int(model->num_col_ - numDeletedCols),
                 int(model->num_row_ - numDeletedRows), int(numNonzeros()), model->offset_);
    for (HighsInt j = 0; j < model->num_col_; ++j)
      if (!colDeleted[j])
        std::fprintf(output, "col %d %a %a %a %d\n", int(postsolve_stack.getOrigColIndex(j)),
                     model->col_lower_[j], model->col_upper_[j], model->col_cost_[j],
                     int(model->integrality_.empty() ? HighsVarType::kContinuous : model->integrality_[j]));
    for (HighsInt i = 0; i < model->num_row_; ++i)
      if (!rowDeleted[i])
        std::fprintf(output, "row %d %a %a\n", int(postsolve_stack.getOrigRowIndex(i)),
                     model->row_lower_[i], model->row_upper_[i]);
    std::vector<std::vector<HighsInt>> entries(model->num_col_);
    for (HighsInt p = 0; p < HighsInt(Avalue.size()); ++p)
      if (Avalue[p] != 0.) entries[Acol[p]].push_back(p);
    for (HighsInt j = 0; j < model->num_col_; ++j)
      for (const auto p : entries[j])
        std::fprintf(output, "entry %d %d %a\n", int(postsolve_stack.getOrigColIndex(j)),
                     int(postsolve_stack.getOrigRowIndex(Arow[p])), Avalue[p]);
    std::fclose(output);
  };
'''
    anchor = "  HPRESOLVE_CHECKED_CALL(presolveRows());"
    code = anchored(code, anchor, state_writer + anchor)
    for phase, anchor in (("initial-rows", "  HPRESOLVE_CHECKED_CALL(presolveRows());"),
                          ("initial-columns", "  HPRESOLVE_CHECKED_CALL(presolveCols());")):
        code = anchored(code, anchor, anchor + f'''
  if (mipsolver && layer_search::trace)
    std::fprintf(layer_search::trace, "presolve-pass %d {phase} %d %d %d %zu\\n",
                 int(mipsolver->submip_level), int(model->num_col_ - numDeletedCols),
                 int(model->num_row_ - numDeletedRows), int(numNonzeros()),
                 postsolve_stack.numReductions());
  writeState("{phase}");''')
    source = source[:begin] + code + source[end:]
    begin = source.index("HPresolve::Result HPresolve::fastPresolveLoop(")
    end = source.index("HPresolve::Result HPresolve::presolve(", begin)
    code = source[begin:end]
    checkpoints = (
        ("singletons", "removeRowSingletons(postsolve_stack));"),
        ("changed-rows", "presolveChangedRows(postsolve_stack));"),
        ("doubletons", "removeDoubletonEquations(postsolve_stack));"),
        ("singleton-columns", "presolveColSingletons(postsolve_stack));"),
        ("changed-columns", "presolveChangedCols(postsolve_stack));"),
    )
    for label, anchor in checkpoints:
        code = anchored(code, anchor, anchor + f'''
    if (mipsolver && mipsolver->submip_level == 0 && layer_search::trace)
      std::fprintf(layer_search::trace, "presolve-fast {label} %d %d %d %zu\\n",
                   int(model->num_col_ - numDeletedCols), int(model->num_row_ - numDeletedRows),
                   int(numNonzeros()), postsolve_stack.numReductions());''')
    source = source[:begin] + code + source[end:]
    begin = source.index("    // Start of main presolve loop", begin)
    end = source.index("    if (!reducedToEmpty()) report();", begin)
    code = state_writer + source[begin:end]
    code = anchored(code, "    // Start of main presolve loop",
                    "    int outerPass = 0;\n    int strengthenPass = 0;\n    // Start of main presolve loop")
    labels = (
        ("fast", "      storeCurrentProblemSize();"),
        ("conflict", "      HighsInt numColsEliminatedFourierMotzkin = 0;"),
        ("fourier", "      if (reducedToEmpty()) break;"),
        ("aggregator", "      if (problemSizeReduction() > 0.05) continue;"),
        ("sparsify", "        double nzReduction ="),
        ("parallel", "        ++numParallelRowColCalls;"),
        ("strengthen", "        assert(num_strengthened >= 0);"),
        ("before-dominated", "      if (mipsolver != nullptr && numCliquesBeforeProbing == -1)"),
        ("after-dominated", "      // enumerate solutions"),
        ("probing", "        tryProbing = probingContingent"),
    )
    for label, anchor in labels:
        pad = anchor[:len(anchor) - len(anchor.lstrip())]
        milestone = f'''{pad}if (mipsolver && mipsolver->submip_level == 0 && layer_search::trace) {{
{pad}  std::fprintf(layer_search::trace, "presolve-outer %d {label} %d %d %d %zu\\n",
{pad}               outerPass, int(model->num_col_ - numDeletedCols),
{pad}               int(model->num_row_ - numDeletedRows), int(numNonzeros()),
{pad}               postsolve_stack.numReductions());
{pad}}}
'''
        milestone += f'''{pad}if (!mipsolver && layer_search::capture_root_lp)
{pad}  std::fprintf(layer_search::trace, "root-lp-presolve %d {label} %d %d %d %zu\\n",
{pad}               outerPass, int(model->num_col_ - numDeletedCols),
{pad}               int(model->num_row_ - numDeletedRows), int(numNonzeros()),
{pad}               postsolve_stack.numReductions());
'''
        if label == "fast":
            milestone += ('      if (outerPass == 0) writeState("fast");\n'
                          '      if (outerPass == 1) writeState("after-parallel");\n'
                          '      if (outerPass == 2) writeState("after-enumeration");\n'
                          '      if (outerPass == 3) writeState("before-probing");\n'
                          '      if (outerPass == 4) writeState("after-probing-fast");\n'
                          '      if (outerPass == 5) writeState("after-probing-parallel-fast");\n'
                          '      ++outerPass;\n')
        if label == "parallel":
            milestone += ('        if (numParallelRowColCalls == 0) writeState("parallel");\n'
                          '        if (numParallelRowColCalls == 2) writeState("parallel-after-enumeration");\n'
                          '        if (outerPass == 5) writeState("after-probing-parallel");\n')
        if label in ("conflict", "fourier", "aggregator", "sparsify"):
            milestone += f'{pad}if (mipsolver && mipsolver->submip_level == 1 && outerPass == 1) writeState("child-after-{label}");\n'
        if label == "strengthen":
            milestone += '        if (strengthenPass++ == 0) writeState("strengthen");\n'
        if label == "probing":
            milestone += ('        if (outerPass == 4) writeState("after-first-probing");\n'
                          '        if (outerPass == 6) writeState("after-second-probing");\n'
                          '        if (outerPass == 7) writeState("after-third-probing");\n')
        if label == "before-dominated":
            milestone += '      if (strengthenPass == 1) writeState("after-strengthen");\n'
        if label == "after-dominated":
            milestone += '      if (strengthenPass == 1) writeState("after-dominated");\n'
        code = code.replace(anchor, milestone + anchor, 1)
    anchor = "        HPRESOLVE_TIMED_CHECKED_CALL(\n            kPresolveClockParallelRowsAndCols,"
    code = anchored(code, anchor, '        if (numParallelRowColCalls == 0) writeState("before-parallel");\n' + anchor)
    anchor = "        HPRESOLVE_CHECKED_CALL(enumerateSolutions(postsolve_stack));"
    code = anchored(code, anchor, anchor + r'''
        if (layer_search::trace && mipsolver->submip_level == 0)
          std::fprintf(layer_search::trace, "presolve-outer %d enumeration %d %d %d %zu\n",
                       outerPass, int(model->num_col_ - numDeletedCols),
                       int(model->num_row_ - numDeletedRows), int(numNonzeros()),
                       postsolve_stack.numReductions());
        if (strengthenPass == 1) writeState("enumeration");
        if (outerPass == 4) writeState("probing-input");
        if (outerPass == 6) writeState("second-probing-input");
        if (outerPass == 7) writeState("third-probing-input");''')
    code += '    if (layer_search::capture_root_lp && !mipsolver) writeState("final");\n'
    source = source[:begin] + code + source[end:]
    begin = source.index("HPresolve::Result HPresolve::removeRowSingletons(")
    end = source.index("HPresolve::Result HPresolve::presolveColSingletons(", begin)
    anchor = "    HPRESOLVE_CHECKED_CALL(rowPresolve(postsolve_stack, row));"
    code = anchored(source[begin:end], anchor, r'''    if (layer_search::trace && mipsolver && mipsolver->submip_level == 1 &&
        std::getenv("LPIP_LAYER_RENS_LIVE") && rowsize[row] == 0) {
      const auto lower = model->row_lower_[row];
      const auto upper = model->row_upper_[row];
      const auto original = postsolve_stack.getOrigRowIndex(row);
      auto result = rowPresolve(postsolve_stack, row);
      if (result == Result::kPrimalInfeasible)
        std::fprintf(layer_search::trace, "child-empty-conflict %d %a %a\n",
                     int(original), lower, upper);
      HPRESOLVE_CHECKED_CALL(result);
    } else {
      HPRESOLVE_CHECKED_CALL(rowPresolve(postsolve_stack, row));
    }''')
    source = source[:begin] + code + source[end:]
    begin = source.index("HPresolve::Result HPresolve::presolveChangedRows(")
    end = source.index("HPresolve::Result HPresolve::presolveChangedCols(", begin)
    anchor = "    HPRESOLVE_CHECKED_CALL(rowPresolve(postsolve_stack, row));"
    code = anchored(source[begin:end], anchor, r'''    const char* probe = std::getenv("LPIP_LAYER_PRESOLVE_PROBE_ROW");
    int original = postsolve_stack.getOrigRowIndex(row);
    if (mipsolver && mipsolver->submip_level == 0 && probe && std::abs(original - std::atoi(probe)) <= 1)
      if (auto* log = layer_sweep::rule_trace()) {
        std::fprintf(log, "fast-row-entry %d %a %a", original, model->row_lower_[row], model->row_upper_[row]);
        for (const auto& nz : getRowVector(row))
          std::fprintf(log, " %d %a %a %a", int(postsolve_stack.getOrigColIndex(nz.index())), nz.value(),
                       model->col_lower_[nz.index()], model->col_upper_[nz.index()]);
        std::fprintf(log, "\n");
      }
''' + anchor)
    source = source[:begin] + code + source[end:]
    begin = source.index("HPresolve::Result HPresolve::checkOriginalModelBounds() {")
    start = source.index("\n", begin)
    end = source.index("\n}", start)
    check_bounds = anchored(source[start:end], "  const bool is_mip = mipsolver != nullptr;",
                            "  const bool is_mip = true;")
    check_bounds = check_bounds.replace("return Result::kPrimalInfeasible;", "return false;")
    check_bounds = anchored(check_bounds, "return Result::kOk;", "return true;")
    return source + r'''
bool layer_search::presolve_bounds(HighsLp& lp, double primal_feastol) {
  auto* model = &lp;
''' + check_bounds + "\n}\n"



def mip_variable_bound_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    anchor = "            // origin is invalidated when row bounds change"
    return anchored(source, anchor, r'''            if (layer_search::trace && mipsolver->submip_level == 0) {
              auto& records = mipsolver->mipdata_->postSolveStack;
              std::fprintf(layer_search::trace, "bound-aggregation %d %d %d %a",
                           int(records.getOrigRowIndex(row)), int(records.getOrigColIndex(col)),
                           int(direction), baseBound);
              for (const auto& var : clique) {
                const auto& data = *boundsMap.find(var.col);
                const auto origin = data.originalBound.origin;
                std::fprintf(layer_search::trace, " %d %d %a %d", int(records.getOrigColIndex(var.col)),
                             int(var.val), data.standardBound.coef,
                             origin < 0 ? -1 : int(records.getOrigRowIndex(origin)));
              }
              std::fprintf(layer_search::trace, "\n");
            }

''' + anchor)


def mip_implications_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    anchor = "  HighsInt numImplications = -stackimplicstart;"
    source = anchored(source, anchor, anchor + r'''
  const auto traceProbe = [&](bool infeasible) {
    if (!layer_search::trace || mipsolver.submip_level != 0) return;
    const auto& indices = mipsolver.mipdata_->postSolveStack;
    const HighsInt unsafeStart = dualFixProbingActive
        ? globaldomain.getDualFixProbingPropagation().getZeroCostFixingPosition()
        : kHighsIInf;
    std::fprintf(layer_search::trace, "probe-side %d %d %d %d %d %d\n",
                 int(indices.getOrigColIndex(col)), int(val), int(infeasible),
                 int(dualFixProbingActive), int(domchgstack.size()) - int(stackimplicstart),
                 unsafeStart == kHighsIInf ? -1 : int(unsafeStart - stackimplicstart));
    for (HighsInt i = stackimplicstart; i < HighsInt(domchgstack.size()); ++i) {
      const auto& change = domchgstack[i];
      const auto& reason = domchgreason[i];
      int origin = -1;
      if (reason.type == HighsDomain::Reason::kCliqueTable)
        origin = 2 * indices.getOrigColIndex(reason.index >> 1) + (reason.index & 1);
      else if (reason.type == HighsDomain::Reason::kModelRowLower ||
               reason.type == HighsDomain::Reason::kModelRowUpper)
        origin = indices.getOrigRowIndex(reason.index);
      std::fprintf(layer_search::trace, "probe-bound %d %d %d %a %d %d\n",
                   int(indices.getOrigColIndex(col)), int(val),
                   int(indices.getOrigColIndex(change.column)), change.boundval,
                   int(change.boundtype), int(reason.type));
      std::fprintf(layer_search::trace, "probe-reason %d\n", origin);
    }
  };
''')
    source = anchored(source, "    if (!globaldomain.infeasible()) return false;",
                      "    if (!globaldomain.infeasible()) return false;\n    traceProbe(true);")
    root_start = source.index("void HighsImplications::separateImpliedBounds(")
    root_end = source.index("void HighsImplications::cleanupVarbounds(", root_start)
    code = source[root_start:root_end]
    marker = "      const bool probing_result = runProbing(col, numboundchgs);"
    code = anchored(code, marker, r'''      const size_t first = globaldom.getDomainChangeStack().size();
''' + marker + r'''
      if (layer_search::trace && mipsolver.submip_level == 0 && std::getenv("LPIP_LAYER_ROOT_LP"))
        for (size_t k = first; k < globaldom.getDomainChangeStack().size(); ++k) {
          const auto& change = globaldom.getDomainChangeStack()[k];
          const auto& indices = mipsolver.mipdata_->postSolveStack;
          std::fprintf(layer_search::trace, "root-probe-global %d %d %a %d\n",
                       int(indices.getOrigColIndex(col)),
                       int(indices.getOrigColIndex(change.column)),
                       change.boundval, int(change.boundtype));
        }
''')
    marker = '''      cutpool.addCut(mipsolver, inds.data(), vals.data(), 2, rhs,
                     !mipsolver.isColContinuous(implCol), false, false, false);'''
    code = anchored(code, marker, r'''      const HighsInt added = cutpool.addCut(mipsolver, inds.data(), vals.data(), 2, rhs,
                                             !mipsolver.isColContinuous(implCol), false, false, false);
      if (layer_search::trace && mipsolver.submip_level == 0 && std::getenv("LPIP_LAYER_ROOT_LP"))
        std::fprintf(layer_search::trace, "root-implied-cut %a %d %a %d %a %d\n",
                     rhs, int(inds[0]), vals[0], int(inds[1]), vals[1], int(added >= 0));
''')
    source = source[:root_start] + code + source[root_end:]
    return anchored(source, "  HighsInt stackimplicend = domchgstack.size();",
                    "  traceProbe(false);\n  HighsInt stackimplicend = domchgstack.size();")


def mip_probing_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    anchor = "    pdqsort(binaries.begin(), binaries.end());"
    source = anchored(source, anchor, anchor + r'''
    if (layer_search::trace && mipsolver->submip_level == 0)
      for (const auto& candidate : binaries)
        std::fprintf(layer_search::trace, "probing-rank %d %lld %d %d\n",
                     int(postsolve_stack.getOrigColIndex(std::get<3>(candidate))),
                     (long long)std::get<0>(candidate), int(std::get<1>(candidate)),
                     int(std::get<2>(candidate)));
''')
    anchor = "      const bool probing_result = implications.runProbing(i, numBoundChgs);"
    source = anchored(source, anchor, r'''
      const size_t probeGlobalStart = domain.getDomainChangeStack().size();
      const bool probing_result = implications.runProbing(i, numBoundChgs);
      if (layer_search::trace && mipsolver->submip_level == 0)
        for (size_t p = probeGlobalStart; p < domain.getDomainChangeStack().size(); ++p) {
          const auto& change = domain.getDomainChangeStack()[p];
          std::fprintf(layer_search::trace, "probe-global %d %d %a %d\n",
                       int(postsolve_stack.getOrigColIndex(i)),
                       int(postsolve_stack.getOrigColIndex(change.column)),
                       change.boundval, int(change.boundtype));
        }
      if (layer_search::trace && mipsolver->submip_level == 0)
        std::fprintf(layer_search::trace, "probing-decision %d %d %d %zu %zu %d\n",
                     int(postsolve_stack.getOrigColIndex(i)), int(probing_result),
                     int(numBoundChgs), implications.substitutions.size(),
                     cliquetable.getSubstitutions().size(),
                     int(domain.getChangedCols().size()));
''')

    anchor = "    // finalise probing"
    return anchored(source, anchor, r'''
    if (layer_search::trace && mipsolver->submip_level == 0)
      std::fprintf(layer_search::trace, "probe-pass-stop %d %d %d %d %lld %lld %d %d\n",
                   int(numProbed - oldNumProbed), int(probingContingent), int(numDel),
                   int(probingEarlyAbort), (long long)cliquetable.numNeighbourhoodQueries,
                   (long long)splayContingent, int(numFail), int(num_binary));
''' + anchor)


def mip_probing_undo_trace(source):
    source = '#include "search_trace.hpp"\n' + source
    start = source.index("HPresolve::Result HPresolve::finaliseProbing(")
    before, source = source[:start], source[start:]
    marker = "  // apply changes from probing"
    source = anchored(source, marker, r'''  if (layer_search::trace && mipsolver->submip_level == 1 &&
      layer_search::top_level_submips == 3 && std::getenv("LPIP_LAYER_ENUMERATION_ORDER")) {
    for (HighsInt row : cliquetable.getDeletedRows())
      std::fprintf(layer_search::trace, "child-clique-delete %d\n",
                   int(postsolve_stack.getOrigRowIndex(row)));
    for (const auto& extension : cliquetable.getCliqueExtensions())
      std::fprintf(layer_search::trace, "child-clique-lift %d %d %d\n",
                   int(postsolve_stack.getOrigRowIndex(extension.first)),
                   int(postsolve_stack.getOrigColIndex(extension.second.col)),
                   int(extension.second.val));
  }
''' + marker)
    anchor = "      postsolve_stack.removedFixedCol(i, model->col_lower_[i], 0.0,"
    source = anchored(source, anchor, r'''      if (layer_search::trace && mipsolver->submip_level == 0)
        std::fprintf(layer_search::trace, "probe-undo-fixed %d %a\n",
                     int(postsolve_stack.getOrigColIndex(i)), model->col_lower_[i]);
''' + anchor)
    for anchor, eliminated, retained, scale, offset in (
        ("    postsolve_stack.doubletonEquation(\n        -1, substitution.substcol,",
         "substitution.substcol", "substitution.staycol", "substitution.scale", "substitution.offset"),
        ("    postsolve_stack.doubletonEquation(\n        -1, subst.substcol,",
         "subst.substcol", "subst.replace.col", "scale", "offset"),
    ):
        source = anchored(source, anchor, f'''    if (layer_search::trace && mipsolver->submip_level == 0)
      std::fprintf(layer_search::trace, "probe-undo-substituted %d %d %a %a\\n",
                   int(postsolve_stack.getOrigColIndex({eliminated})),
                   int(postsolve_stack.getOrigColIndex({retained})), {scale}, {offset});
''' + anchor)
    return before + source


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--reference-build", type=Path, required=True)
    p.add_argument("--highs-source", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--program", choices=["checkpoint", "scale", "factor", "simplex", "sweep", "domain", "search"], default="checkpoint")
    a = p.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    cache = (a.reference_build / "CMakeCache.txt").read_text()
    old, = re.findall(r"^CMAKE_HOME_DIRECTORY:INTERNAL=(.+)$", cache, re.M)
    def revision(path):
        return subprocess.check_output(["git", "-C", path, "rev-parse", "HEAD"], text=True).strip()

    head = revision(a.highs_source)
    if head != PIN and not (a.program in ("simplex", "sweep", "domain", "search") and head == RELEASE):
        raise ValueError(f"reference expected {PIN}, found {head}")
    archive_head = revision(old)
    if archive_head not in (PIN, RELEASE):
        raise ValueError(f"static build must use {PIN} or its release base {RELEASE}, found {archive_head}")
    commands = subprocess.check_output(["ninja", "-C", a.reference_build, "-t", "commands"], text=True)
    build = Build(a.reference_build, a.highs_source, a.out, old, head, commands.splitlines())
    if a.program == "scale":
        # The scaler links only the LP and utility objects, unchanged since RELEASE.
        build.link("scale", [build.compile("scale_reference.cpp")])
        return
    if a.program == "search":
        build.link("search", [
            build.compile("highs/mip/HighsSearch.cpp", search_trace),
            build.compile("highs/mip/HighsMipSolverData.cpp", search_root_trace),
            build.compile("highs/mip/HighsPrimalHeuristics.cpp", search_rounding_trace),
            build.compile("highs/mip/HighsConflictPool.cpp", search_conflict_trace),
            build.compile("highs/mip/HighsCliqueTable.cpp", search_clique_cuts_trace),
            build.compile("highs/mip/HighsSeparation.cpp", search_separation_trace),
            build.compile("highs/mip/HighsTableauSeparator.cpp", search_tableau_trace),
            build.compile("highs/mip/HighsCutGeneration.cpp", search_cut_generation_trace),
            build.compile("highs/mip/HighsTransformedLp.cpp", search_transformed_lp_trace),
            build.compile("highs/mip/HighsPathSeparator.cpp", search_path_trace),
            build.compile("highs/mip/HighsModkSeparator.cpp", search_modk_trace),
            build.compile("highs/mip/HighsLpRelaxation.cpp", search_root_relaxation),
            build.compile("highs/simplex/HEkkDual.cpp", search_root_simplex),
            build.compile("highs/presolve/HPresolve.cpp", search_presolve_trace),
            build.compile("highs/presolve/HPresolveAggregator.cpp", search_child_aggregator_trace),
            build.compile("highs/presolve/HPresolveStrengthenIneq.cpp", search_strengthen_trace),
            build.compile("highs/presolve/HPresolveEnumeration.cpp", search_enumeration_trace),
            build.compile("highs/presolve/HPresolveParallelRowsAndCols.cpp", parallel_rows),
            build.compile("highs/presolve/HPresolveVarBndAggregation.cpp", mip_variable_bound_trace),
            build.compile("highs/presolve/HPresolveProbing.cpp", mip_probing_trace),
            build.compile("highs/presolve/HPresolveProbingUtil.cpp", mip_probing_undo_trace),
            build.compile("highs/mip/HighsImplications.cpp", mip_implications_trace),
            build.compile("highs/ipm/ipx/ipm.cc", search_ipx_iterate_trace),
            build.compile("highs/ipm/ipx/lp_solver.cc", search_ipx_phase_trace),
            build.compile("highs/ipm/ipx/basis.cc", search_ipx_basis_trace),
            build.compile("highs/ipm/ipx/kkt_solver_basis.cc", search_ipx_kkt_trace),
            build.compile("search_reference.cpp"),
        ])
        return
    if a.program == "domain":
        build.link("domain", [
            build.compile("highs/mip/HighsRedcostFixing.cpp", redcost_replay),
            build.compile("domain_reference.cpp"),
        ])
        return
    if a.program == "sweep":
        build.link("sweep", [
            build.compile("highs/presolve/HPresolveInitialSweep.cpp", initial_sweep),
            build.compile("highs/presolve/HPresolve.cpp", main_presolve),
            build.compile("highs/presolve/HPresolveZeroCostSingleton.cpp", zero_cost_singleton),
            build.compile("highs/presolve/HPresolveAggregator.cpp", free_singleton),
            build.compile("highs/presolve/HPresolveParallelRowsAndCols.cpp", parallel_rows),
            build.compile("sweep_reference.cpp"),
        ])
        return
    if a.program == "simplex":
        # The replay calls the standalone LP solver. Both trace-only MIP files
        # added after RELEASE are outside this entry point.
        objects = [
            ("highs/simplex/HEkkDual.cpp", dual_phase),
            ("highs/simplex/HEkkDualRHS.cpp", dual_rhs),
            ("highs/simplex/HEkkDualRow.cpp", dual_row),
            ("highs/simplex/HEkk.cpp", simplex_state),
            ("highs/util/HFactor.cpp", factor),
            ("reference.cpp", None),
            ("replay_reference.cpp", None),
        ]
        with ThreadPoolExecutor(max_workers=3) as pool:
            parts = list(pool.map(lambda item: build.compile(*item), objects))
        build.link("restore", parts)
        build.link("ray", [build.compile("ray_reference.cpp")])
        return
    objects = [
        ("highs/mip/HighsPrimalHeuristics.cpp", heuristic),
        # The two MIP translation units changed between RELEASE and PIN are
        # both rebuilt from the pin. Read pinned bytes regardless of local edits.
        ("highs/mip/HighsMipSolverData.cpp", lambda source: source),
        ("highs/mip/HighsLpRelaxation.cpp", relaxation),
        ("highs/simplex/HEkkDual.cpp", simplex),
        ("reference.cpp", None),
        ("replay_reference.cpp", None),
    ]
    if a.program == "factor":
        objects[3] = ("highs/simplex/HEkkDual.cpp", simplex_factor)
        objects.insert(4, ("highs/util/HFactor.cpp", factor))
    with ThreadPoolExecutor(max_workers=3) as pool:
        parts = list(pool.map(lambda item: build.compile(*item), objects))
    build.link("capture", [str(a.reference_build / "app/CMakeFiles/highs-bin.dir/RunHighs.cpp.o"), *parts[:-1]])
    build.link("restore", parts)
    if a.program == "factor":
        build.link("factor_probe", [build.compile("factor_probe.cpp"), *parts[:-1]])


if __name__ == "__main__":
    main()
