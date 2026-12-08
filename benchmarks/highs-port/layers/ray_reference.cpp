#include <cstdlib>
#include <iostream>
#include "Highs.h"

int main() {
  for (double coefficient : {1., -8., 0.125}) {
    for (int direction : {1, -1}) {
      Highs solver;
      solver.setOptionValue("output_flag", false);
      solver.setOptionValue("threads", 1);
      solver.setOptionValue("parallel", "off");
      solver.setOptionValue("presolve", "off");
      solver.setOptionValue("solver", "simplex");
      solver.setOptionValue("simplex_scale_strategy", 0);
      HighsLp lp;
      lp.num_col_ = lp.num_row_ = 1;
      lp.col_cost_ = {0.};
      lp.col_lower_ = {0.};
      lp.col_upper_ = {0.};
      lp.row_lower_ = {direction > 0 ? 2. : -kHighsInf};
      lp.row_upper_ = {direction < 0 ? -2. : kHighsInf};
      lp.a_matrix_.format_ = MatrixFormat::kColwise;
      lp.a_matrix_.num_col_ = lp.a_matrix_.num_row_ = 1;
      lp.a_matrix_.start_ = {0, 1};
      lp.a_matrix_.index_ = {0};
      lp.a_matrix_.value_ = {coefficient};
      if (solver.passModel(lp) != HighsStatus::kOk ||
          solver.run() != HighsStatus::kOk ||
          solver.getModelStatus() != HighsModelStatus::kInfeasible) return 2;
      double ray = 0.;
      bool present = false;
      if (solver.getDualRay(present, &ray) != HighsStatus::kOk || !present)
        return 3;
      std::cout << coefficient << " " << direction << " " << ray << "\n";
    }
  }
}
