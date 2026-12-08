#include <cstdlib>
#include <iostream>

#include "presolve/HPresolveInitialSweep.h"
#include "presolve/HighsPostsolveStack.h"
#include "sweep_tape.hpp"

FILE* layer_sweep::trace = nullptr;
using layer_sweep::vec;
using layer_sweep::write;

static void model(FILE* f, const HighsLp& lp) {
  write(f, lp.num_col_); write(f, lp.num_row_); write(f, int32_t(lp.sense_));
  write(f, lp.offset_);
  vec(f, lp.col_cost_); vec(f, lp.col_lower_); vec(f, lp.col_upper_);
  vec(f, lp.row_lower_); vec(f, lp.row_upper_);
  vec(f, lp.a_matrix_.start_); vec(f, lp.a_matrix_.index_); vec(f, lp.a_matrix_.value_);
}

static void solution(FILE* f, const HighsSolution& s, const HighsBasis& b) {
  vec(f, s.col_value); vec(f, s.col_dual); vec(f, s.row_dual);
  vec(f, b.col_status); vec(f, b.row_status);
}

static void configure(Highs& solver) {
  solver.setOptionValue("output_flag", false);
  solver.setOptionValue("threads", 1);
  solver.setOptionValue("parallel", "off");
  solver.setOptionValue("solver", "simplex");
}

int main(int argc, char** argv) {
  if (argc != 3 && argc != 4) return 2;
  Highs reader;
  configure(reader);
  if (reader.readModel(argv[1]) == HighsStatus::kError) return 3;
  HighsLp lp = reader.getLp();
  lp.a_matrix_.ensureColwise();
  lp.integrality_.assign(lp.num_col_, HighsVarType::kContinuous);
  if (argc == 4) {
    // A contradiction at the first singleton after fixed-column elimination.
    lp.col_lower_.assign(lp.num_col_, 0.);
    lp.col_upper_ = lp.col_lower_;
    lp.row_lower_[0] = 1.;
    lp.row_upper_[0] = kHighsInf;
  }
  FILE* f = std::fopen(argv[2], "wb");
  if (!f) return 4;
  model(f, lp);
  HighsLp minimization = lp;
  if (lp.sense_ == ObjSense::kMaximize) {
    minimization.sense_ = ObjSense::kMinimize;
    minimization.offset_ = -lp.offset_;
    for (double& c : minimization.col_cost_) c = -c;
  }
  presolve::HighsPostsolveStack stack;
  stack.initializeIndexMaps(lp.num_row_, lp.num_col_);
  const auto& opt = reader.getOptions();
  std::vector<HighsBool> allowed(kPresolveRuleCount, true);
  presolve::HPresolveInitialSweep sweep(minimization, opt, allowed, opt.primal_feasibility_tolerance);
  layer_sweep::trace = f;
  const auto status = sweep.run(stack);
  layer_sweep::trace = nullptr;
  write(f, 'T');
  write(f, int32_t(status));
  if (status == presolve::HPresolveInitialSweep::Result::kOk) {
    write(f, uint64_t(stack.numReductions()));
    model(f, minimization);
    vec(f, stack.getOrigColIndex());
    vec(f, stack.getOrigRowIndex());
    Highs reduced;
    configure(reduced);
    reduced.setOptionValue("presolve", "off");
    HighsSolution s;
    HighsBasis b;
    if (minimization.num_col_ > 0 && reduced.passModel(minimization) == HighsStatus::kOk &&
        reduced.run() == HighsStatus::kOk && reduced.getModelStatus() == HighsModelStatus::kOptimal) {
      s = reduced.getSolution();
      b = reduced.getBasis();
    } else if (!minimization.num_col_ && !minimization.num_row_) {
      s.value_valid = s.dual_valid = b.valid = true;
    }
    const bool undo = s.value_valid && s.dual_valid && b.valid;
    write(f, uint8_t(undo));
    if (undo) {
      solution(f, s, b);
      stack.undo(opt, s, b);
      solution(f, s, b);
    }
  }
  std::fclose(f);

  Highs full;
  configure(full);
  if (std::getenv("LPIP_LAYER_FULL_PRESOLVE_LOG")) {
    full.setOptionValue("output_flag", true);
    full.setOptionValue("presolve_rule_logging", true);
  }
  full.setOptionValue("presolve", "on");
  if (full.passModel(lp) != HighsStatus::kError && full.presolve() != HighsStatus::kError) {
    const HighsLp& final_lp = full.getPresolvedLp();
    std::cout << "sweep " << minimization.num_row_ << " " << minimization.num_col_ << " "
              << minimization.a_matrix_.numNz() << " status " << int32_t(status)
              << " | full " << final_lp.num_row_ << " "
              << final_lp.num_col_ << " " << final_lp.a_matrix_.numNz()
              << " status " << int32_t(full.getModelPresolveStatus()) << "\n";
    const bool empty = full.getModelPresolveStatus() == HighsPresolveStatus::kReducedToEmpty;
    if (full.getModelPresolveStatus() == HighsPresolveStatus::kReduced || empty) {
      FILE* final = std::fopen((std::string(argv[2]) + ".full").c_str(), "wb");
      if (!final) return 5;
      model(final, final_lp);
      const auto* cols = full.getPresolveOrigColsIndex();
      const auto* rows = full.getPresolveOrigRowsIndex();
      std::vector<HighsInt> columns, row_map;
      if (final_lp.num_col_) columns.assign(cols, cols + final_lp.num_col_);
      if (final_lp.num_row_) row_map.assign(rows, rows + final_lp.num_row_);
      vec(final, columns);
      vec(final, row_map);
      Highs reduced;
      configure(reduced);
      reduced.setOptionValue("presolve", "off");
      HighsSolution s;
      HighsBasis b;
      int32_t pivots = 0;
      if (empty) {
        s.value_valid = s.dual_valid = b.valid = true;
      } else if (reduced.passModel(final_lp) != HighsStatus::kError &&
                 reduced.run() == HighsStatus::kOk &&
                 reduced.getModelStatus() == HighsModelStatus::kOptimal) {
        s = reduced.getSolution();
        b = reduced.getBasis();
        pivots = reduced.getInfo().simplex_iteration_count;
      }
      const bool solved = s.value_valid && s.dual_valid && b.valid;
      write(final, uint8_t(solved));
      if (solved) {
        write(final, pivots);
        solution(final, s, b);
        if (full.postsolve(s, b) == HighsStatus::kError)
          return 6;
        solution(final, full.getSolution(), full.getBasis());
      }
      std::fclose(final);
    }
  }
}
