// Standalone reference LP probe for the pinned HiGHS source.
#include "Highs.h"

#include <cstdlib>
#include <iomanip>
#include <iostream>
#include <vector>

template <typename T>
void line(const char* name, const std::vector<T>& values) {
  std::cout << name;
  for (auto value : values) std::cout << ' ' << +value;
  std::cout << '\n';
}

int main(int argc, char** argv) {
  if (argc != 5) {
    std::cerr << "usage: serial_proof_probe MODEL BASIS|- PIVOT_LIMIT SECONDS\n";
    return 2;
  }
  Highs h;
  if (h.setOptionValue("output_flag", false) == HighsStatus::kError ||
      h.setOptionValue("threads", 1) == HighsStatus::kError ||
      h.setOptionValue("presolve", "off") == HighsStatus::kError ||
      h.setOptionValue("solver", "simplex") == HighsStatus::kError ||
      h.setOptionValue("solve_relaxation", true) == HighsStatus::kError ||
      h.setOptionValue("simplex_iteration_limit", std::atoi(argv[3])) ==
          HighsStatus::kError ||
      h.setOptionValue("time_limit", std::atof(argv[4])) ==
          HighsStatus::kError ||
      h.readModel(argv[1]) == HighsStatus::kError)
    return 2;
  if (std::string(argv[2]) != "-" && h.readBasis(argv[2]) == HighsStatus::kError) {
    std::cerr << "incompatible basis file\n";
    return 2;
  }
  if (h.run() == HighsStatus::kError) return 2;
  const auto status = h.getModelStatus();
  const auto& info = h.getInfo();
  std::cout << "status " << h.modelStatusToString(status) << '\n'
            << "pivots " << info.simplex_iteration_count << '\n'
            << std::setprecision(17);
  if (status == HighsModelStatus::kOptimal) {
    std::cout << "objective " << info.objective_function_value << '\n';
    line("point", h.getSolution().col_value);
    line("dual", h.getSolution().row_dual);
  }
  if (status == HighsModelStatus::kInfeasible) {
    bool present = false;
    std::vector<double> ray(h.getLp().num_row_);
    if (h.getDualRay(present, ray.data()) == HighsStatus::kError) return 2;
    if (present) line("ray", ray);
  }
}
