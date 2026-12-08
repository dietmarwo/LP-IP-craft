#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <iostream>
#include <vector>

#include "Highs.h"
#include "mip/HighsCutPool.h"
#include "mip/HighsDomain.h"
#include "mip/HighsMipSolverData.h"
#include "redcost_tape.hpp"

const std::vector<double>* layer_redcost::prices = nullptr;
double layer_redcost::objective = 0.;

template <typename T>
static T read() {
  T value;
  if (!std::cin.read(reinterpret_cast<char*>(&value), sizeof value)) std::exit(2);
  return value;
}

static uint64_t bits(double value) {
  uint64_t word;
  std::memcpy(&word, &value, sizeof word);
  return word;
}

static void read_columns(HighsLp& lp, uint32_t cols) {
  lp.num_col_ = cols;
  lp.col_cost_.resize(cols);
  for (uint32_t j = 0; j < cols; ++j) {
    lp.col_lower_.push_back(read<double>());
    lp.col_upper_.push_back(read<double>());
    lp.integrality_.push_back(read<uint8_t>() ? HighsVarType::kInteger
                                             : HighsVarType::kContinuous);
  }
}

static void model_domains(Highs& highs, HighsCallback& callback, uint32_t count,
                          double feasibility, double epsilon) {
  for (uint32_t i = 0; i < count; ++i) {
    HighsLp lp;
    const auto cols = read<uint32_t>();
    const auto rows = read<uint32_t>();
    lp.num_row_ = rows;
    const auto branches = read<uint32_t>();
    const auto conflicts = read<uint32_t>();
    read_columns(lp, cols);
    lp.a_matrix_.format_ = MatrixFormat::kRowwise;
    lp.a_matrix_.start_ = {0};
    for (uint32_t row = 0; row < rows; ++row) {
      lp.row_lower_.push_back(read<double>());
      lp.row_upper_.push_back(read<double>());
      const auto size = read<uint32_t>();
      for (uint32_t j = 0; j < size; ++j) {
        lp.a_matrix_.index_.push_back(read<uint32_t>());
        lp.a_matrix_.value_.push_back(read<double>());
      }
      lp.a_matrix_.start_.push_back(lp.a_matrix_.index_.size());
    }
    lp.setMatrixDimensions();
    HighsSparseMatrix rowwise = lp.a_matrix_;
    lp.a_matrix_.ensureColwise();
    HighsMipSolver reference(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
    reference.mipdata_.reset(new HighsMipSolverData(reference));
    auto& data = *reference.mipdata_;
    data.feastol = feasibility;
    data.epsilon = epsilon;
    data.ARstart_ = std::move(rowwise.start_);
    data.ARindex_ = std::move(rowwise.index_);
    data.ARvalue_ = std::move(rowwise.value_);
    auto& domain = data.getDomain();
    domain.computeRowActivities();
    for (uint32_t c = 0; c < conflicts; ++c) {
      const auto size = read<uint32_t>();
      std::vector<HighsDomainChange> entries;
      for (uint32_t j = 0; j < size; ++j) {
        const auto col = read<uint32_t>();
        const auto side = read<uint8_t>() ? HighsBoundType::kUpper : HighsBoundType::kLower;
        entries.push_back({read<double>(), static_cast<HighsInt>(col), side});
      }
      data.getConflictPool().addConflictFromOtherPool(entries.data(), entries.size());
    }
    domain.propagate();
    for (uint32_t b = 0; b < branches; ++b) {
      auto col = read<uint32_t>();
      auto side = read<uint8_t>() ? HighsBoundType::kUpper : HighsBoundType::kLower;
      auto bound = read<double>();
      if (domain.infeasible()) continue;
      domain.changeBound(side, col, bound);
      domain.propagate();
    }
    std::cout << "domain " << i << " infeasible " << domain.infeasible() << " changed";
    for (auto col : domain.getChangedCols()) std::cout << " " << col;
    std::cout << "\n";
    const auto& stack = domain.getDomainChangeStack();
    const auto& reasons = domain.getDomainChangeReason();
    const auto& previous = domain.getPreviousBounds();
    for (size_t j = 0; j < stack.size(); ++j) {
      const auto& c = stack[j];
      const auto& r = reasons[j];
      std::cout << c.column << " " << (c.boundtype == HighsBoundType::kUpper ? 'U' : 'L')
                << " " << bits(c.boundval) << " " << r.type << " " << r.index
                << " " << bits(previous[j].first) << " " << previous[j].second << "\n";
    }
  }
}

static void cut_pools(Highs& highs, HighsCallback& callback, uint32_t count, double feasibility,
                      double epsilon) {
  for (uint32_t i = 0; i < count; ++i) {
    HighsLp lp;
    const auto cols = read<uint32_t>();
    const auto age = read<uint32_t>();
    const auto soft = read<uint32_t>();
    const auto steps = read<uint32_t>();
    read_columns(lp, cols);
    HighsMipSolver reference(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
    reference.mipdata_.reset(new HighsMipSolverData(reference));
    reference.mipdata_->feastol = feasibility;
    reference.mipdata_->epsilon = epsilon;
    std::deque<HighsCutPool> pools;
    pools.emplace_back(cols, age, soft, 0);
    auto& pool = pools.front();
    for (uint32_t step = 0; step < steps; ++step) {
      const char action = read<char>();
      std::cout << i << " " << step << " " << action;
      if (action == 'I') {
        const auto size = read<uint32_t>();
        const double rhs = read<double>();
        std::vector<HighsInt> ids(size);
        std::vector<double> vals(size);
        for (uint32_t j = 0; j < size; ++j) {
          ids[j] = read<uint32_t>();
          vals[j] = read<double>();
        }
        const auto id = pool.addCut(reference, ids.data(), vals.data(), size, rhs, true, false, false);
        std::cout << " " << id;
      } else if (action == 'S') {
        std::vector<double> xs(cols);
        for (double& x : xs) x = read<double>();
        HighsCutSet cutset;
        pool.separate(xs, reference.mipdata_->getDomain(), cutset, feasibility, pools);
        for (HighsInt row = 0; row < cutset.numCuts(); ++row) {
          const auto b = cutset.ARstart_[row];
          const auto e = cutset.ARstart_[row + 1];
          std::cout << " " << cutset.cutindices[row] << " " << bits(cutset.upper_[row]) << " " << e - b;
          for (HighsInt p = b; p != e; ++p)
            std::cout << " " << cutset.ARindex_[p] << " " << bits(cutset.ARvalue_[p]);
        }
      } else if (action == 'R') {
        pool.lpCutRemoved(read<uint32_t>());
      } else if (action == 'A') {
        pool.performAging();
      } else {
        std::exit(3);
      }
      std::cout << " counts " << pool.getNumCuts() << " " << pool.getNumAvailableCuts() << "\n";
    }
  }
}

static void reduced_cost(Highs& highs, HighsCallback& callback, uint32_t count,
                         double feasibility, double epsilon) {
  for (uint32_t i = 0; i < count; ++i) {
    HighsLp lp;
    const auto cols = read<uint32_t>();
    const double objective = read<double>();
    const double cutoff = read<double>();
    read_columns(lp, cols);
    lp.a_matrix_.format_ = MatrixFormat::kColwise;
    lp.a_matrix_.start_.resize(cols + 1);
    lp.setMatrixDimensions();
    std::vector<double> costs(cols);
    for (double& c : costs) c = read<double>();
    HighsMipSolver reference(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
    reference.mipdata_.reset(new HighsMipSolverData(reference));
    auto& data = *reference.mipdata_;
    data.feastol = feasibility;
    data.epsilon = epsilon;
    for (uint32_t j = 0; j < cols; ++j)
      if (reference.isColIntegral(j)) data.integral_cols.push_back(j);
    auto& domain = data.getDomain();
    data.ARstart_ = {0};
    domain.computeRowActivities();
    // Feed the reference the common LP response. This isolation includes
    // the exact no-proof control path for deferred binary changes.
    layer_redcost::prices = &costs;
    layer_redcost::objective = objective;
    HighsRedcostFixing fixing;
    fixing.propagateRedCost(reference, domain, domain, data.getLp(), data.getConflictPool(),
                             data.getPseudoCost(), cutoff);
    layer_redcost::prices = nullptr;
    std::cout << "redcost " << i << " " << domain.infeasible();
    for (const auto& c : domain.getDomainChangeStack())
      std::cout << " " << c.column << " " << (c.boundtype == HighsBoundType::kUpper ? 'U' : 'L')
                << " " << bits(c.boundval);
    std::cout << "\n";
  }
}

static void composed_cliques(Highs& highs, HighsCallback& callback, uint32_t count,
                             double feasibility, double epsilon) {
  for (uint32_t i = 0; i < count; ++i) {
    const HighsInt groups = read<uint32_t>();
    HighsLp lp;
    lp.num_col_ = 3 * groups;
    lp.num_row_ = 3 * groups;
    lp.col_lower_.resize(lp.num_col_, 0.);
    lp.col_upper_.resize(lp.num_col_, 1.);
    lp.col_cost_.resize(lp.num_col_);
    for (double& c : lp.col_cost_) c = read<double>();
    lp.integrality_.resize(lp.num_col_, HighsVarType::kInteger);
    lp.row_lower_.resize(lp.num_row_, 1.);
    lp.row_upper_.resize(lp.num_row_, kHighsInf);
    lp.a_matrix_.format_ = MatrixFormat::kRowwise;
    lp.a_matrix_.start_ = {0};
    for (HighsInt g = 0; g < groups; ++g) {
      for (const auto& edge : {std::pair<int, int>{0, 1}, {0, 2}, {1, 2}}) {
        lp.a_matrix_.index_.push_back(3 * g + edge.first);
        lp.a_matrix_.index_.push_back(3 * g + edge.second);
        lp.a_matrix_.value_.push_back(1.);
        lp.a_matrix_.value_.push_back(1.);
        lp.a_matrix_.start_.push_back(lp.a_matrix_.index_.size());
      }
    }
    lp.setMatrixDimensions();
    lp.a_matrix_.ensureColwise();
    HighsMipSolver mip(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
    mip.mipdata_.reset(new HighsMipSolverData(mip));
    auto& data = *mip.mipdata_;
    data.feastol = feasibility;
    data.epsilon = epsilon;
    for (HighsInt j = 0; j < lp.num_col_; ++j) data.integral_cols.push_back(j);
    for (HighsInt g = 0; g < groups; ++g) {
      for (const auto& edge : {std::pair<int, int>{0, 1}, {0, 2}, {1, 2}}) {
        HighsCliqueTable::CliqueVar literals[] = {
            {3 * g + edge.first, 0}, {3 * g + edge.second, 0}};
        data.cliquetable.doAddClique(literals, 2);
      }
    }
    Highs solver;
    solver.setOptionValue("output_flag", false);
    solver.setOptionValue("threads", 1);
    solver.setOptionValue("parallel", "off");
    solver.setOptionValue("presolve", "off");
    solver.setOptionValue("solver", "simplex");
    solver.setOptionValue("simplex_strategy", 1);
    solver.setOptionValue("simplex_dual_edge_weight_strategy", 2);
    solver.setOptionValue("dual_simplex_cost_perturbation_multiplier", 0.);
    HighsLp continuous = lp;
    continuous.integrality_.clear();
    if (solver.passModel(continuous) == HighsStatus::kError || solver.run() == HighsStatus::kError ||
        solver.getModelStatus() != HighsModelStatus::kOptimal) std::exit(4);
    const auto point = solver.getSolution().col_value;
    std::cout << "warm " << i << " " << solver.getInfo().simplex_iteration_count
              << " " << bits(solver.getObjectiveValue()) << "\n";
    int64_t queries = 0;
    HighsRandom random(0);
    data.cliquetable.separateCliques(mip, point, data.getCutPool(), feasibility, random, queries);
    HighsCutSet set;
    data.getCutPool().separate(point, data.getDomain(), set, feasibility, data.cutpools);
    for (HighsInt row = 0; row < set.numCuts(); ++row) {
      const auto b = set.ARstart_[row];
      const auto e = set.ARstart_[row + 1];
      std::cout << "row " << set.cutindices[row] << " " << bits(set.upper_[row]);
      for (HighsInt p = b; p != e; ++p)
        std::cout << " " << set.ARindex_[p] << " " << bits(set.ARvalue_[p]);
      std::cout << "\n";
    }
    if (set.empty() ||
        solver.addRows(set.numCuts(), set.lower_.data(), set.upper_.data(), set.ARindex_.size(),
                       set.ARstart_.data(), set.ARindex_.data(), set.ARvalue_.data()) == HighsStatus::kError ||
        solver.run() == HighsStatus::kError || solver.getModelStatus() != HighsModelStatus::kOptimal)
      std::exit(5);
    std::cout << "post " << i << " " << solver.getInfo().simplex_iteration_count
              << " " << bits(solver.getObjectiveValue()) << " point";
    for (double x : solver.getSolution().col_value) std::cout << " " << bits(x + 0.);
    std::cout << " basis";
    for (auto s : solver.getBasis().col_status) std::cout << " " << int(s);
    for (auto s : solver.getBasis().row_status) std::cout << " " << int(s);
    std::cout << "\n";
  }
}

int main(int argc, char** argv) {
  const double feasibility = read<double>();
  const double epsilon = read<double>();
  const uint32_t count = read<uint32_t>();
  Highs highs;
  highs.setOptionValue("output_flag", false);
  highs.setOptionValue("threads", 1);
  HighsCallback callback(&highs);
  if (argc == 2) {
    if (std::string(argv[1]) == "--cuts")
      cut_pools(highs, callback, count, feasibility, epsilon);
    else if (std::string(argv[1]) == "--redcost")
      reduced_cost(highs, callback, count, feasibility, epsilon);
    else if (std::string(argv[1]) == "--compose")
      composed_cliques(highs, callback, count, feasibility, epsilon);
    else
      model_domains(highs, callback, count, feasibility, epsilon);
    return 0;
  }
  for (uint32_t i = 0; i < count; ++i) {
    HighsLp lp;
    const auto cols = read<uint32_t>();
    const auto size = read<uint32_t>();
    const double lower = read<double>();
    const double upper = read<double>();
    read_columns(lp, cols);
    std::vector<HighsInt> indices(size);
    std::vector<double> values(size);
    for (uint32_t j = 0; j < size; ++j) {
      indices[j] = read<uint32_t>();
      values[j] = read<double>();
    }
    HighsMipSolver reference(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
    reference.mipdata_.reset(new HighsMipSolverData(reference));
    reference.mipdata_->feastol = feasibility;
    reference.mipdata_->epsilon = epsilon;
    HighsDomain domain(reference);
    std::vector<HighsDomainChange> changes(size);
    for (const bool hi : {true, false}) {
      const double rhs = hi ? upper : lower;
      if (!std::isfinite(rhs)) continue;
      HighsInt infinite;
      HighsCDouble activity;
      auto* ind = indices.data();
      auto* val = values.data();
      HighsInt n;
      if (hi) {
        domain.computeMinActivity(0, size, ind, val, infinite, activity);
        n = domain.propagateRowUpper(ind, val, size, rhs, activity, infinite, changes.data());
      } else {
        domain.computeMaxActivity(0, size, ind, val, infinite, activity);
        n = domain.propagateRowLower(ind, val, size, rhs, activity, infinite, changes.data());
      }
      std::cout << i << " " << (hi ? 'U' : 'L') << " " << infinite
                << " " << bits(double(activity)) << " " << n;
      for (HighsInt j = 0; j < n; ++j) {
        const auto& c = changes[j];
        std::cout << " " << c.column << " " << (c.boundtype == HighsBoundType::kUpper ? 'U' : 'L')
                  << " " << bits(c.boundval);
      }
      std::cout << "\n";
    }
  }
}
