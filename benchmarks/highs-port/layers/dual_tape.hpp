// Binary inputs and outputs at the serial dual simplex decision boundaries.
#ifndef LPIP_LAYER_DUAL_TAPE_HPP
#define LPIP_LAYER_DUAL_TAPE_HPP
#include "factor_tape.hpp"
#include "simplex/HEkkDualRHS.h"
#include "simplex/HEkkDualRow.h"

namespace layer_dual {
using layer_factor::vec;
using layer_factor::write;

inline FILE* stream() {
  static FILE* file = [] {
    const char* path = std::getenv("LPIP_LAYER_DUAL_TAPE");
    FILE* result = path ? std::fopen(path, "wb") : nullptr;
    if (path && !result) std::abort();
    return result;
  }();
  return layer_reference::trace ? file : nullptr;
}

inline uint64_t state(const HighsRandom& random) {
  static_assert(sizeof(HighsRandom) == sizeof(uint64_t),
                "the 32-bit reference generator is one 64-bit state");
  uint64_t value;
  std::memcpy(&value, &random, sizeof(value));
  return value;
}

inline void scan(const HEkkDualRHS& rhs, uint64_t initial_seed, HighsInt start,
                 HighsInt winner, double merit, bool refresh) {
  FILE* f = stream();
  if (!f) return;
  const auto& ekk = rhs.ekk_instance_;
  const int32_t rows = ekk.lp_.num_row_;
  const int32_t count = rhs.workCount;
  write(f, 'L');
  write(f, int32_t(ekk.iteration_count_));
  write(f, rows);
  write(f, count);
  write(f, rhs.workCutoff);
  write(f, initial_seed);
  write(f, state(ekk.random_));
  write(f, int32_t(start));
  write(f, int32_t(winner));
  write(f, merit);
  write(f, uint8_t(refresh));
  const int32_t size = std::abs(count);
  for (int32_t pos = 0; pos < size; ++pos) {
    const int32_t row = count < 0 ? pos : rhs.workIndex[pos];
    write(f, row);
    write(f, rhs.work_infeasibility[row]);
    write(f, ekk.dual_edge_weight_[row]);
  }
}

inline void infeasibilities(const HEkkDualRHS& rhs, double density) {
  FILE* f = stream();
  if (!f) return;
  const auto& ekk = rhs.ekk_instance_;
  write(f, 'K');
  write(f, int32_t(ekk.iteration_count_));
  write(f, density);
  vec(f, rhs.work_infeasibility);
  vec(f, ekk.dual_edge_weight_);
  write(f, int32_t(rhs.workCount));
  write(f, rhs.workCutoff);
  if (rhs.workCount > 0)
    vec(f, std::vector<HighsInt>(rhs.workIndex.begin(), rhs.workIndex.begin() + rhs.workCount));
}

inline void entries(FILE* f, const HEkkDualRow& ratio) {
  write(f, int32_t(ratio.workCount));
  for (int32_t pos = 0; pos < ratio.workCount; ++pos) {
    write(f, int32_t(ratio.workData[pos].first));
    write(f, ratio.workData[pos].second);
  }
}

inline void possible(const HEkkDualRow& ratio) {
  FILE* f = stream();
  if (!f) return;
  const auto& ekk = ratio.ekk_instance_;
  write(f, 'Q');
  write(f, int32_t(ekk.iteration_count_));
  write(f, int32_t(ekk.info_.update_count));
  write(f, ratio.workDelta);
  write(f, ekk.options_->dual_feasibility_tolerance);
  write(f, int32_t(ratio.packCount));
  for (int32_t pos = 0; pos < ratio.packCount; ++pos) {
    const int32_t j = ratio.packIndex[pos];
    write(f, j);
    write(f, ratio.packValue[pos]);
    write(f, ratio.workMove[j]);
    write(f, ratio.workDual[j]);
    write(f, ratio.workRange[j]);
    write(f, int32_t(ratio.workNumTotPermutation[j]));
  }
  write(f, ratio.workTheta);
  entries(f, ratio);
}

inline HighsInt final_choice(const HEkkDualRow& ratio, HighsInt status) {
  FILE* f = stream();
  if (!f) return status;
  write(f, 'E');
  write(f, int32_t(status));
  if (!status) {
    write(f, int32_t(ratio.workPivot));
    write(f, ratio.workAlpha);
    write(f, ratio.workTheta);
    entries(f, ratio);
  }
  return status;
}

inline void random_init(const HEkk& ekk, uint64_t initial_state) {
  FILE* f = stream();
  if (!f) return;
  write(f, 'R');
  write(f, int32_t(ekk.options_->random_seed));
  write(f, initial_state);
  vec(f, ekk.info_.numColPermutation_);
  vec(f, ekk.info_.numTotPermutation_);
  vec(f, ekk.info_.numTotRandomValue_);
  write(f, state(ekk.random_));
}

inline void problem(const Highs& solver) {
  FILE* f = stream();
  if (!f) return;
  const auto& lp = solver.getLp();
  const auto& options = solver.getOptions();
  const auto& basis = solver.getBasis();
  write(f, 'O');
  write(f, int32_t(layer_reference::step));
  write(f, int32_t(options.random_seed));
  write(f, int32_t(options.simplex_scale_strategy));
  write(f, int32_t(options.allowed_matrix_scale_factor));
  write(f, options.dual_simplex_cost_perturbation_multiplier);
  vec(f, lp.col_cost_);
  vec(f, lp.col_lower_);
  vec(f, lp.col_upper_);
  vec(f, lp.row_lower_);
  vec(f, lp.row_upper_);
  write(f, uint8_t(basis.valid));
  vec(f, basis.col_status);
  vec(f, basis.row_status);
}

inline void terminal(const Highs& solver) {
  FILE* f = stream();
  if (!f) return;
  const auto& info = solver.getInfo();
  const auto& point = solver.getSolution();
  write(f, 'T');
  write(f, int32_t(layer_reference::step));
  write(f, int32_t(solver.getModelStatus()));
  write(f, int32_t(info.simplex_iteration_count));
  write(f, info.objective_function_value);
  vec(f, point.col_value);
  vec(f, point.row_dual);
}

inline void pricing_matrix(const HEkk& ekk) {
  FILE* f = stream();
  if (!f) return;
  const auto& matrix = ekk.lp_.a_matrix_;
  write(f, 'J');
  write(f, int32_t(matrix.num_col_));
  write(f, int32_t(matrix.num_row_));
  vec(f, matrix.start_);
  vec(f, matrix.index_);
  vec(f, matrix.value_);
  vec(f, ekk.basis_.nonbasicFlag_);
}

inline void matrix_update(HighsInt entering, HighsInt leaving) {
  FILE* f = stream();
  if (!f) return;
  write(f, 'M');
  write(f, int32_t(entering));
  write(f, int32_t(leaving));
}

inline void sparse(FILE* f, const HVector& vector) {
  write(f, int32_t(vector.count));
  for (HighsInt pos = 0; pos < vector.count; ++pos) {
    const auto row = vector.index[pos];
    write(f, int32_t(row));
    write(f, vector.array[row]);
  }
}

inline void price(const HEkk& ekk, bool quad, double density,
                  const HVector& input, const HVector& result) {
  FILE* f = stream();
  if (!f) return;
  write(f, 'P');
  write(f, int32_t(ekk.iteration_count_));
  write(f, uint8_t(quad));
  write(f, int32_t(ekk.info_.price_strategy));
  write(f, density);
  sparse(f, input);
  sparse(f, result);
}

inline void phase_entry(const HEkk& ekk, const HEkkDualRHS& rhs, HighsInt phase,
                        int32_t edge_mode, bool force_phase_two) {
  FILE* f = stream();
  if (!f) return;
  const auto& info = ekk.info_;
  write(f, 'S');
  write(f, int32_t(phase));
  write(f, edge_mode);
  write(f, uint8_t(ekk.simplex_in_scaled_space_));
  write(f, uint8_t(force_phase_two));
  write(f, uint8_t(info.store_squared_primal_infeasibility));
  write(f, int32_t(info.price_strategy));
  write(f, ekk.options_->primal_feasibility_tolerance);
  write(f, ekk.options_->dual_feasibility_tolerance);
  write(f, ekk.options_->dual_simplex_pivot_growth_tolerance);
  write(f, info.factor_pivot_threshold);
  write(f, ekk.options_->factor_pivot_tolerance);
  write(f, uint8_t(ekk.options_->no_unnecessary_rebuild_refactor));
  write(f, state(ekk.random_));
  write(f, int32_t(ekk.iteration_count_));
  write(f, int32_t(info.update_limit));
  write(f, int32_t(info.update_count));
  write(f, ekk.build_synthetic_tick_);
  write(f, ekk.total_synthetic_tick_);
  write(f, info.row_ep_density);
  write(f, info.row_ap_density);
  write(f, info.col_aq_density);
  write(f, info.col_BFRT_density);
  write(f, info.row_DSE_density);
  write(f, info.primal_col_density);
  write(f, info.dual_col_density);
  vec(f, ekk.basis_.basicIndex_);
  vec(f, ekk.basis_.nonbasicMove_);
  vec(f, info.numTotPermutation_);
  vec(f, info.workLower_);
  vec(f, info.workUpper_);
  vec(f, info.workRange_);
  vec(f, info.workCost_);
  vec(f, info.workShift_);
  vec(f, info.workValue_);
  vec(f, info.workDual_);
  vec(f, info.baseValue_);
  vec(f, ekk.dual_edge_weight_);
  vec(f, rhs.work_infeasibility);
  write(f, int32_t(rhs.workCount));
  write(f, rhs.workCutoff);
  if (rhs.workCount > 0)
    vec(f, std::vector<HighsInt>(rhs.workIndex.begin(), rhs.workIndex.begin() + rhs.workCount));
}

template<class T> void fingerprint(FILE* f, const std::vector<T>& values) {
  uint64_t sum = 14695981039346656037ULL;
  layer_factor::hash(sum, values);
  write(f, sum);
}

inline void phase_pivot(const HEkk& ekk, HighsInt row, HighsInt entering,
                        HighsInt leaving, HighsInt reason) {
  FILE* f = stream();
  if (!f) return;
  write(f, 'Z');
  write(f, int32_t(ekk.iteration_count_));
  write(f, int32_t(row));
  write(f, int32_t(entering));
  write(f, int32_t(leaving));
  write(f, int32_t(reason));
  write(f, state(ekk.random_));
  fingerprint(f, ekk.basis_.basicIndex_);
  fingerprint(f, ekk.basis_.nonbasicMove_);
  fingerprint(f, ekk.info_.baseValue_);
  fingerprint(f, ekk.info_.workDual_);
  fingerprint(f, ekk.dual_edge_weight_);
  fingerprint(f, ekk.info_.workValue_);
  fingerprint(f, ekk.info_.workShift_);
}
}
#endif
