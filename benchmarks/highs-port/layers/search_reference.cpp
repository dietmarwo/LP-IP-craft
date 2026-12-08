// Differential driver for serial MIP decisions. HiGHS is an external oracle.
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <string>
#include <utility>
#include <vector>

#include "Highs.h"
#include "mip/HighsMipSolver.h"
#include "mip/HighsMipSolverData.h"
#include "mip/HighsNodeQueue.h"
#include "mip/HighsPseudocost.h"
#include "search_trace.hpp"

FILE* layer_search::trace = nullptr;
bool layer_search::capture_root_lp = false;
bool layer_search::root_lp_seen = false;
bool layer_search::warm_lp_seen = false;
int layer_search::cut_lp_seen = 0;
int layer_search::top_level_submips = 0;
HighsInt layer_search::tableau_row = -1;
int layer_search::tableau_sign = 0;
HighsInt layer_search::path_row = -1;
int layer_search::path_sign = 0;

static uint64_t bits(double x) {
  uint64_t value;
  std::memcpy(&value, &x, sizeof value);
  return value;
}

static double number() {
  std::string token;
  std::cin >> token;
  return std::stod(token);
}

static HighsDomainChange change() {
  HighsInt column;
  char side;
  std::cin >> column >> side;
  return {number(), column, side == 'U' ? HighsBoundType::kUpper : HighsBoundType::kLower};
}

static void show(const HighsNodeQueue& queue, HighsInt columns) {
  const auto size = queue.getBestBoundDomchgStackSize();
  std::cout << " state " << queue.numNodes() << " " << queue.numActiveNodes()
            << " " << bits(queue.getBestLowerBound())
            << " " << (size == kHighsIInf ? -1 : size);
  for (HighsInt col = 0; col < columns; ++col)
    std::cout << " " << queue.numNodesUp(col) << " " << queue.numNodesDown(col);
  std::cout << "\n";
}

static void queue_replay() {
  HighsInt columns;
  std::cin >> columns;
  HighsNodeQueue queue;
  queue.setNumCol(columns);
  char mode;
  while (std::cin >> mode) {
    std::cout << mode;
    if (mode == 'I') {
      const double lb = number();
      const double estimate = number();
      HighsInt depth, count;
      std::cin >> depth >> count;
      std::vector<HighsDomainChange> changes;
      for (HighsInt i = 0; i < count; ++i) changes.push_back(change());
      // Branch positions encode a monotone external event ID for the replay.
      std::vector<HighsInt> label(1);
      std::cin >> label[0];
      std::cout << " " << bits(queue.emplaceNode(
          std::move(changes), std::move(label), lb, estimate, depth));
    } else if (mode == 'L') {
      queue.setOptimalityLimit(number());
    } else if (mode == 'P') {
      std::cout << " " << bits(queue.performBounding(number()));
    } else if (mode == 'G') {
      HighsInt col;
      std::cin >> col;
      const double lb = number();
      const double ub = number();
      const double tol = number();
      HighsCDouble weight = 0.;
      queue.checkGlobalBounds(col, lb, ub, tol, weight);
      std::cout << " " << bits(double(weight));
    } else if (mode == 'Q') {
      HighsInt col;
      std::cin >> col;
      const double value = number();
      std::cout << " " << queue.numNodesUp(col, value) << " " << queue.numNodesDown(col, value);
    } else if (mode == 'B' || mode == 'E') {
      if (queue.empty()) {
        std::cout << " -1";
      } else {
        auto node = mode == 'B' ? queue.popBestBoundNode() : queue.popBestNode();
        std::cout << " " << node.branchings[0];
      }
    } else {
      std::exit(2);
    }
    show(queue, columns);
  }
}

static void score_replay() {
  HighsInt columns, reliable;
  std::cin >> columns >> reliable;
  Highs highs;
  HighsCallback callback(&highs);
  HighsLp lp;
  lp.num_col_ = columns;
  HighsMipSolver mip(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
  HighsPseudocost score(mip);
  score.setMinReliable(reliable);
  char command;
  while (std::cin >> command) {
    if (command == 'A') {
      score.increaseConflictWeight();
    } else if (command == 'D') {
      score.setDegeneracyFactor(number());
    } else if (command == 'M') {
      std::cin >> reliable;
      score.setMinReliable(reliable);
    } else {
      HighsInt col;
      std::cin >> col;
      if (command == 'G') {
        const double step = number();
        score.addObservation(col, step, number());
      } else if (command == 'Q') {
        const double point = number();
        const double offset = number();
        std::cout << "Q " << col << " "
          << score.getNumObservationsUp(col) << " " << score.getNumObservationsDown(col)
          << " " << score.isReliableUp(col) << " " << score.isReliableDown(col)
          << " " << bits(score.getAvgPseudocost())
          << " " << bits(score.getPseudocostUp(col, point))
          << " " << bits(score.getPseudocostDown(col, point))
          << " " << bits(score.getPseudocostUp(col, point, offset))
          << " " << bits(score.getPseudocostDown(col, point, offset))
          << " " << bits(score.getScore(col, point))
          << " " << bits(score.getScoreUp(col, point))
          << " " << bits(score.getScoreDown(col, point)) << "\n";
      } else {
        char side;
        std::cin >> side;
        const bool up = side == 'L';
        if (command == 'I') {
          HighsInt count;
          std::cin >> count;
          score.addInferenceObservation(col, count, up);
        } else if (command == 'C') {
          score.addCutoffObservation(col, up);
        } else if (command == 'F') {
          if (up)
            score.increaseConflictScoreUp(col);
          else
            score.increaseConflictScoreDown(col);
        } else {
          std::exit(2);
        }
      }
    }
  }
}

static void cutoff_replay() {
  std::string label;
  while (std::cin >> label) {
    const double scale = number();
    HighsLp lp;
    lp.num_col_ = 1;
    lp.col_lower_ = {0.};
    lp.col_upper_ = {1.};
    lp.col_cost_ = {scale == 0. ? 1. : 1. / scale};
    lp.integrality_ = {scale == 0. ? HighsVarType::kContinuous : HighsVarType::kInteger};
    lp.offset_ = number();
    Highs highs;
    HighsCallback callback(&highs);
    HighsMipSolver mip(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
    mip.mipdata_.reset(new HighsMipSolverData(mip));
    auto& data = *mip.mipdata_;
    data.feastol = number();
    data.epsilon = number();
    data.objectiveFunction.checkIntegrality(1e-9);
    if (data.objectiveFunction.integralScale() != scale) std::exit(5);
    const double upper = number();
    const double absolute = number();
    const double relative = number();
    std::cout << label << " " << bits(data.computeNewUpperLimit(upper, 0., 0.))
              << " " << bits(data.computeNewUpperLimit(upper, absolute, relative)) << "\n";
  }
}

static void branch_replay() {
  std::string label;
  while (std::cin >> label) {
    HighsInt columns;
    bool final_selection;
    std::cin >> columns >> final_selection;
    const double tol = number();
    double minimum = number();
    Highs highs;
    HighsCallback callback(&highs);
    HighsLp lp;
    lp.num_col_ = columns;
    HighsMipSolver mip(callback, highs.getOptions(), lp, HighsSolution{}, false, 0);
    HighsPseudocost score(mip);
    std::vector<std::pair<HighsInt, double>> fractional;
    std::vector<double> up, down;
    std::vector<bool> up_reliable, down_reliable;
    std::vector<HighsInt> up_nodes, down_nodes;
    for (HighsInt j = 0; j < columns; ++j) {
      const double point = number();
      const double step = number();
      score.addObservation(j, step, number());
      fractional.emplace_back(j, point);
      up.push_back(number());
      down.push_back(number());
      bool ur, dr;
      HighsInt un, dn;
      std::cin >> ur >> dr >> un >> dn;
      up_reliable.push_back(ur);
      down_reliable.push_back(dr);
      up_nodes.push_back(un);
      down_nodes.push_back(dn);
    }
    const auto best = layer_search::rank_candidates(score, fractional, up, down, up_reliable,
                                                        down_reliable, up_nodes, down_nodes,
                                                        tol, minimum, final_selection);
    std::cout << label << " " << best << " " << bits(minimum);
    for (HighsInt j = 0; j < columns; ++j)
      std::cout << " " << up_reliable[j] << " " << down_reliable[j];
    std::cout << "\n";
  }
}

static void bounds_replay() {
  std::string label;
  while (std::cin >> label) {
    HighsLp lp;
    std::cin >> lp.num_col_ >> lp.num_row_;
    const double tol = number();
    for (HighsInt j = 0; j < lp.num_col_; ++j) {
      lp.col_lower_.push_back(number());
      lp.col_upper_.push_back(number());
      bool integral;
      std::cin >> integral;
      lp.integrality_.push_back(integral ? HighsVarType::kInteger : HighsVarType::kContinuous);
    }
    for (HighsInt i = 0; i < lp.num_row_; ++i) {
      lp.row_lower_.push_back(number());
      lp.row_upper_.push_back(number());
    }
    const bool viable = layer_search::presolve_bounds(lp, tol);
    std::cout << label << " " << viable;
    for (HighsInt j = 0; j < lp.num_col_; ++j)
      std::cout << " " << bits(lp.col_lower_[j]) << " " << bits(lp.col_upper_[j]);
    std::cout << "\n";
  }
}

static int center() {
  HighsLp lp;
  if (!(std::cin >> lp.num_col_ >> lp.num_row_)) return 2;
  lp.col_cost_.assign(lp.num_col_, 0);
  for (HighsInt j = 0; j < lp.num_col_; ++j) {
    lp.col_lower_.push_back(number());
    lp.col_upper_.push_back(number());
  }
  for (HighsInt i = 0; i < lp.num_row_; ++i) {
    lp.row_lower_.push_back(number());
    lp.row_upper_.push_back(number());
  }
  auto& matrix = lp.a_matrix_;
  matrix.format_ = MatrixFormat::kColwise;
  matrix.num_col_ = lp.num_col_;
  matrix.num_row_ = lp.num_row_;
  matrix.start_.clear();
  for (HighsInt j = 0; j < lp.num_col_; ++j) {
    matrix.start_.push_back(matrix.index_.size());
    HighsInt count;
    std::cin >> count;
    while (count-- > 0) {
      HighsInt i;
      std::cin >> i;
      matrix.index_.push_back(i);
      matrix.value_.push_back(number());
    }
  }
  matrix.start_.push_back(matrix.index_.size());
  // The root controller computes the center once on the initial reduced LP.
  Highs solver;
  solver.setOptionValue("output_flag", false);
  solver.setOptionValue("threads", 1);
  solver.setOptionValue("presolve", "off");
  solver.setOptionValue("solver", "ipx");
  solver.setOptionValue("ipm_iteration_limit", 200);
  solver.setOptionValue("run_crossover", "off");
  solver.setOptionValue("run_centring", true);
  const HighsInt columns = lp.num_col_;
  if (solver.passModel(std::move(lp)) == HighsStatus::kError ||
      solver.run() == HighsStatus::kError) return 3;
  const auto& point = solver.getSolution().col_value;
  if (point.size() != static_cast<size_t>(columns)) return 4;
  std::cout << std::setprecision(17);
  for (double x : point) std::cout << x << ' ';
  std::cout << '\n';
  return 0;
}

static int live(int argc, char** argv) {
  if (argc != 6) return 2;
  FILE* tape = std::fopen(argv[3], "wb");
  if (!tape) return 2;
  layer_search::trace = tape;
  Highs solver;
  solver.setOptionValue("output_flag", false);
  solver.setOptionValue("threads", 1);
  solver.setOptionValue("parallel", "off");
  solver.setOptionValue("random_seed", 0);
  solver.setOptionValue("simplex_strategy", 1);
  solver.setOptionValue("presolve", argv[4]);
  solver.setOptionValue("mip_max_nodes", std::stoi(argv[5]));
  solver.setOptionValue("time_limit", 45.);
  if (solver.readModel(argv[2]) == HighsStatus::kError) return 3;
  const auto result = solver.run();
  const auto& info = solver.getInfo();
  if (solver.getSolution().value_valid) {
    std::fprintf(tape, "point");
    for (const double value : solver.getSolution().col_value)
      std::fprintf(tape, " %a", value);
    std::fputc('\n', tape);
  }
  std::fprintf(tape, "finish %d %lld %d %a %a\n",
               int(solver.getModelStatus()), (long long)info.mip_node_count,
               int(info.simplex_iteration_count), info.objective_function_value,
               info.mip_dual_bound);
  layer_search::trace = nullptr;
  std::fclose(tape);
  return result == HighsStatus::kError ? 4 : 0;
}

int main(int argc, char** argv) {
  if (argc < 2) return 2;
  const std::string mode = argv[1];
  if (mode == "queue") queue_replay();
  else if (mode == "score") score_replay();
  else if (mode == "cutoff") cutoff_replay();
  else if (mode == "branch") branch_replay();
  else if (mode == "bounds") bounds_replay();
  else if (mode == "center") return center();
  else if (mode == "live") return live(argc, argv);
  else return 2;
}
