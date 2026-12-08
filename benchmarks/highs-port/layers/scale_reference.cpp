// Direct differential oracle for the model representation and scaling layer.
#include <cstdint>
#include <cstring>
#include <iostream>
#include "lp_data/HighsLpUtils.h"

template <class T> void integers(std::vector<T>& a) {
  size_t n; std::cin >> n; a.resize(n);
  for (T& x : a) std::cin >> x;
}

static double from_bits() {
  uint64_t u; std::cin >> std::hex >> u >> std::dec;
  double value;
  std::memcpy(&value, &u, sizeof(value));
  return value;
}

static void floats(std::vector<double>& a) {
  size_t n; std::cin >> n; a.resize(n);
  for (double& x : a) x = from_bits();
}

template <class T> void line(const char* key, const std::vector<T>& a) {
  std::cout << key;
  for (const T& x : a) std::cout << ' ' << x;
  std::cout << '\n';
}

template <> void line(const char* key, const std::vector<double>& a) {
  std::cout << key << std::hex;
  for (double x : a) {
    uint64_t bits;
    std::memcpy(&bits, &x, sizeof(bits));
    std::cout << ' ' << bits;
  }
  std::cout << std::dec << '\n';
}

static void output(const HighsLp& a, bool newly_scaled) {
  std::cout << "stage " << newly_scaled << ' ' << a.is_scaled_ << ' '
            << a.scale_.strategy << ' ' << int(a.sense_) << '\n';
  line("start", a.a_matrix_.start_);
  line("index", a.a_matrix_.index_);
  line("value", a.a_matrix_.value_);
  line("col-scale", a.scale_.col);
  line("row-scale", a.scale_.row);
  line("col-lower", a.col_lower_);
  line("col-upper", a.col_upper_);
  line("row-lower", a.row_lower_);
  line("row-upper", a.row_upper_);
  line("cost", a.col_cost_);
  line("offset", std::vector<double>{a.offset_});
  std::vector<double> lower = a.col_lower_, upper = a.col_upper_, cost;
  for (double x : a.col_cost_) cost.push_back(int(a.sense_) * x);
  for (HighsInt i = 0; i < a.num_row_; ++i) {
    lower.push_back(-a.row_upper_[i]); upper.push_back(-a.row_lower_[i]);
    cost.push_back(0);
  }
  line("work-lower", lower);
  line("work-upper", upper);
  line("work-cost", cost);
}

int main() {
  HighsLp a;
  int format, sense;
  std::cin >> a.num_col_ >> a.num_row_ >> format >> sense;
  a.sense_ = static_cast<ObjSense>(sense);
  a.offset_ = from_bits();
  a.a_matrix_.format_ = static_cast<MatrixFormat>(format);
  a.setMatrixDimensions();
  integers(a.a_matrix_.start_); integers(a.a_matrix_.index_);
  floats(a.a_matrix_.value_); floats(a.col_cost_);
  floats(a.col_lower_); floats(a.col_upper_);
  floats(a.row_lower_); floats(a.row_upper_);
  a.ensureColwise();
  int count;
  std::cin >> count;
  HighsOptions options;
  options.output_flag = false;
  for (int i = 0; i < count; ++i) {
    int strategy, limit;
    std::cin >> strategy >> limit;
    if (strategy < 0) {
      a.unapplyScale();
      output(a, false);
    } else {
      options.allowed_matrix_scale_factor = limit;
      options.simplex_scale_strategy = strategy;
      const bool changed = considerScaling(options, a);
      output(a, changed);
    }
  }
  return std::cin.fail() ? 1 : 0;
}
