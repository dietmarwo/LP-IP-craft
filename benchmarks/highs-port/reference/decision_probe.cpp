// Process-isolated benchmark probe linked to the pinned HiGHS release library.
#include <cstdint>
#include <cstring>
#include <iomanip>
#include <iostream>
#include <sstream>
#include <stdexcept>

#include "Highs.h"
#include "lp_data/HighsLpUtils.h"
#include "mip/HighsMipSolverData.h"

namespace {

template <typename T>
T read() {
  T value;
  if (!(std::cin >> value)) throw std::runtime_error("Invalid probe input");
  return value;
}

double readDouble() {
  const uint64_t bits = std::stoull(read<std::string>(), nullptr, 16);
  double value;
  static_assert(sizeof value == sizeof bits);
  std::memcpy(&value, &bits, sizeof value);
  return value;
}

template <typename T, typename Reader>
std::vector<T> readVector(size_t length, Reader reader) {
  std::vector<T> values;
  values.reserve(length);
  for (size_t i = 0; i < length; ++i) values.push_back(reader());
  return values;
}

std::string bits(double value) {
  uint64_t raw;
  std::memcpy(&raw, &value, sizeof raw);
  std::ostringstream formatted;
  formatted << '"' << std::hex << std::setw(16) << std::setfill('0') << raw
            << '"';
  return formatted.str();
}

template <typename T, typename Encoder>
std::string array(const std::vector<T>& values, Encoder encode) {
  std::ostringstream json;
  json << '[';
  for (size_t i = 0; i < values.size(); ++i) {
    if (i) json << ',';
    json << encode(values[i]);
  }
  json << ']';
  return json.str();
}

HighsLp readModel() {
  HighsLp model;
  model.num_col_ = read<HighsInt>();
  model.num_row_ = read<HighsInt>();
  const auto nnz = read<HighsInt>();
  model.sense_ = ObjSense::kMinimize;
  model.offset_ = readDouble();
  model.col_cost_ = readVector<double>(model.num_col_, readDouble);
  model.col_lower_ = readVector<double>(model.num_col_, readDouble);
  model.col_upper_ = readVector<double>(model.num_col_, readDouble);
  model.integrality_ = readVector<HighsVarType>(model.num_col_, []() {
    return read<int>() ? HighsVarType::kInteger : HighsVarType::kContinuous;
  });
  model.row_lower_ = readVector<double>(model.num_row_, readDouble);
  model.row_upper_ = readVector<double>(model.num_row_, readDouble);
  model.a_matrix_.format_ = MatrixFormat::kRowwise;
  model.a_matrix_.num_col_ = model.num_col_;
  model.a_matrix_.num_row_ = model.num_row_;
  model.a_matrix_.start_ = readVector<HighsInt>(model.num_row_ + 1, read<HighsInt>);
  model.a_matrix_.index_ = readVector<HighsInt>(nnz, read<HighsInt>);
  model.a_matrix_.value_ = readVector<double>(nnz, readDouble);
  model.ensureColwise();
  return model;
}

std::string modelSnapshot(HighsLp model) {
  model.ensureRowwise();
  const auto& matrix = model.a_matrix_;
  auto integer = [](HighsVarType kind) {
    return kind == HighsVarType::kInteger ? 1 : 0;
  };
  auto index = [](HighsInt value) { return value; };
  std::ostringstream json;
  json << "{\"offset\":" << bits(model.offset_)
       << ",\"sense\":\"" << (model.sense_ == ObjSense::kMinimize
                                   ? "minimize" : "maximize") << '"'
       << ",\"columns\":" << model.num_col_
       << ",\"rows\":" << model.num_row_
       << ",\"objective\":" << array(model.col_cost_, bits)
       << ",\"lower\":" << array(model.col_lower_, bits)
       << ",\"upper\":" << array(model.col_upper_, bits)
       << ",\"integrality\":" << array(model.integrality_, integer)
       << ",\"row_lower\":" << array(model.row_lower_, bits)
       << ",\"row_upper\":" << array(model.row_upper_, bits)
       << ",\"indptr\":" << array(matrix.start_, index)
       << ",\"indices\":" << array(matrix.index_, index)
       << ",\"values\":" << array(matrix.value_, bits) << '}';
  return json.str();
}

void checkStatus(HighsStatus status) {
  if (status == HighsStatus::kError) throw std::runtime_error("HiGHS API error");
}

void setup(Highs& highs) {
  checkStatus(highs.setOptionValue("output_flag", false));
  checkStatus(highs.setOptionValue("threads", 1));
  checkStatus(highs.setOptionValue("random_seed", 0));
  checkStatus(highs.setOptionValue("mip_feasibility_tolerance", 1e-7));
  checkStatus(highs.setOptionValue("mip_abs_gap", 0.0));
  checkStatus(highs.setOptionValue("mip_rel_gap", 0.0));
  checkStatus(highs.setOptionValue("presolve", "off"));
}

void candidate(const HighsLp& model) {
  const auto x = readVector<double>(model.num_col_, readDouble);
  Highs configured;
  setup(configured);
  HighsCallback callback(&configured);
  HighsMipSolver solver(callback, configured.getOptions(), model,
                        HighsSolution{}, true, 1);
  solver.timer_.start();
  solver.mipdata_ = std::make_unique<HighsMipSolverData>(solver);
  auto& data = *solver.mipdata_;
  data.init();
  data.setupDomainPropagation();
  data.checkObjIntegrality();
  data.nodequeue.setNumCol(model.num_col_);

  std::vector<double> row_values;
  checkStatus(calculateRowValuesQuad(model, x, row_values));
  MipViolation violation;
  HighsCDouble objective = 0;
  const bool original_feasible =
      solver.solutionFeasible(&model, x, &row_values, violation, objective);

  const double old_search_limit = data.upper_limit + model.offset_;
  const double old_optimality_limit = data.optimality_limit + model.offset_;
  const bool accepted = data.trySolution(x, kSolutionSourceHeuristic) &&
                        !data.getSolution().empty();
  std::cout << "{\"decision\":\"" << (accepted ? "accepted" : "rejected")
            << "\",\"objective\":" << bits(double(objective))
            << ",\"candidate\":" << array(x, bits)
            << ",\"incumbent_objective\":"
            << (accepted ? bits(solver.solution_objective_) : "null")
            << ",\"original_feasible\":" << (original_feasible ? "true" : "false")
            << ",\"max_bound_violation\":" << bits(violation.bound_violation)
            << ",\"max_row_violation\":" << bits(violation.row_violation)
            << ",\"max_integrality_violation\":" << bits(violation.integrality_violation)
            << ",\"old_search_limit\":" << bits(old_search_limit)
            << ",\"old_optimality_limit\":" << bits(old_optimality_limit)
            << ",\"new_search_limit\":" << bits(data.upper_limit + model.offset_)
            << ",\"new_optimality_limit\":" << bits(data.optimality_limit + model.offset_)
            << ",\"mip_feasibility_tolerance\":" << bits(data.feastol)
            << ",\"repair_lp_iterations\":" << data.total_repair_lp_iterations
            << "}\n";
}

void cutoff(const HighsLp& model) {
  const double incumbent = readDouble();  // Min-oriented and offset-free.
  const double feasibility = readDouble();
  const double absolute_gap = readDouble();
  const double relative_gap = readDouble();
  Highs configured;
  setup(configured);
  checkStatus(configured.setOptionValue("mip_feasibility_tolerance", feasibility));
  HighsCallback callback(&configured);
  HighsMipSolver solver(callback, configured.getOptions(), model,
                        HighsSolution{}, true, 1);
  solver.mipdata_ = std::make_unique<HighsMipSolverData>(solver);
  auto& data = *solver.mipdata_;
  data.init();
  data.checkObjIntegrality();
  std::cout << "{\"scale\":" << bits(data.objectiveFunction.integralScale())
            << ",\"feasibility\":" << bits(data.feastol)
            << ",\"epsilon\":" << bits(data.epsilon)
            << ",\"improvement\":" << bits(data.computeNewUpperLimit(incumbent, 0.0, 0.0))
            << ",\"gap\":" << bits(data.computeNewUpperLimit(incumbent, absolute_gap, relative_gap))
            << '}';
}

void prune(HighsLp model) {
  const double bound = readDouble();
  const double cutoff = readDouble();
  const auto depth = read<HighsInt>();
  model.col_lower_ = readVector<double>(model.num_col_, readDouble);
  model.col_upper_ = readVector<double>(model.num_col_, readDouble);

  HighsNodeQueue queue;
  queue.setNumCol(model.num_col_);
  queue.emplaceNode({}, {}, bound - model.offset_, bound - model.offset_,
                    depth);
  queue.performBounding(cutoff - model.offset_);

  std::cout << "{\"decision\":\""
            << (queue.numNodes() == 0 ? "pruned" : "kept")
            << "\",\"bound\":" << bits(bound)
            << ",\"cutoff\":" << bits(cutoff)
            << ",\"node_domain\":{\"lower\":" << array(model.col_lower_, bits)
            << ",\"upper\":" << array(model.col_upper_, bits) << '}'
            << ",\"source\":\"HighsNodeQueue::performBounding\"}\n";
}


void relax(HighsLp model) {
  model.integrality_.clear();
  Highs relaxation;
  setup(relaxation);
  checkStatus(relaxation.setOptionValue("solver", "simplex"));
  checkStatus(relaxation.setOptionValue("simplex_iteration_limit", 10000));
  checkStatus(relaxation.passModel(std::move(model)));
  checkStatus(relaxation.run());
  auto status = relaxation.getModelStatus();
  auto& solution = relaxation.getSolution();
  auto& basis = relaxation.getBasis();
  auto basisStatus = [](HighsBasisStatus s) {
    return static_cast<HighsInt>(s);
  };

  std::cout << "{"
            << "\"status\":\"" << relaxation.modelStatusToString(status) << '"'
            << ",\"bound\":"
            << (status == HighsModelStatus::kOptimal
                    ? bits(relaxation.getObjectiveValue()) : "null")
            << ",\"pivots\":" << relaxation.getInfo().simplex_iteration_count
            << ",\"primal\":" << array(solution.col_value, bits)
            << ",\"row_duals\":" << array(solution.row_dual, bits)
            << ",\"reduced_costs\":" << array(solution.col_dual, bits)
            << ",\"column_basis\":" << array(basis.col_status, basisStatus)
            << ",\"row_basis\":" << array(basis.row_status, basisStatus)
            << "}";
}

}  // namespace

int main() {
  try {
    highs::parallel::initialize_scheduler(1);
    const auto mode = read<std::string>();
    auto model = readModel();
    std::cout << "{\"loaded_model\":" << modelSnapshot(model) << ",\"result\":";
    if (mode == "candidate")
      candidate(model);
    else if (mode == "cutoff")
      cutoff(model);
    else if (mode == "prune")
      prune(std::move(model));
    else if (mode == "relax")
      relax(std::move(model));
    else if (mode == "solve") {
      Highs highs;
      setup(highs);
      checkStatus(highs.passModel(std::move(model)));
      checkStatus(highs.writeModel(read<std::string>()));
      checkStatus(highs.run());
      std::cout << "{\"status\":\""
                << highs.modelStatusToString(highs.getModelStatus())
                << "\",\"objective\":" << bits(highs.getObjectiveValue())
                << ",\"nodes\":" << highs.getInfo().mip_node_count
                << ",\"pivots\":" << highs.getInfo().simplex_iteration_count
                << "}\n";
    } else {
      throw std::runtime_error("Unrecognized probe mode");
    }
    std::cout << "}\n";
  } catch (const std::exception& error) {
    std::cerr << error.what() << '\n';
    return 1;
  }
}
