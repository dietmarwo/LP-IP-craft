// Test-only transcript of the public LP operations that reconstruct a warm
// HiGHS relaxation. Numerical decisions are made by the running solver.
#include "reference.hpp"
#include "dual_tape.hpp"

#include <cstdint>
#include <cstdlib>
#include <fstream>
#include <iostream>
#include <stdexcept>
#include <type_traits>

namespace layer_reference {
thread_local int step = 0;
thread_local FILE* trace = nullptr;
bool mutate = false;
static bool capturing = false;
static bool selected = false;
static int call = 0;
static int batch = 0;
static bool first = true;
static bool pending = false;
static std::string folder;

static void check(bool ok, const std::string& message) {
  if (!ok) throw std::runtime_error(message);
}

struct File {
  std::ofstream out;
  std::ifstream in;

  File(const std::string& path, bool writing)
      : out(writing ? std::ofstream(path, std::ios::binary) : std::ofstream()),
        in(writing ? std::ifstream() : std::ifstream(path, std::ios::binary)) {
    check(writing ? bool(out) : bool(in), "open " + path);
  }

  template <class T> void operator()(T& value) {
    static_assert(std::is_arithmetic<T>::value || std::is_enum<T>::value, "numeric checkpoint data");
    if (out.is_open()) {
      out.write(reinterpret_cast<const char*>(&value), sizeof(T));
      check(bool(out), "write checkpoint");
    } else {
      in.read(reinterpret_cast<char*>(&value), sizeof(T));
      check(bool(in), "read checkpoint");
    }
  }

  template <class T> void operator()(std::vector<T>& value) {
    uint64_t size = value.size();
    (*this)(size);
    check(size <= 20000000, "invalid vector size");
    if (in.is_open()) value.resize(size);
    for (auto& x : value) (*this)(x);
  }

  void operator()(std::string& value) {
    uint64_t size = value.size();
    (*this)(size);
    check(size < 1000000, "invalid string size");
    if (in.is_open()) value.resize(size);
    for (auto& x : value) (*this)(x);
  }
};

static void model(File& f, HighsLp& a) {
  f(a.num_col_); f(a.num_row_); f(a.sense_); f(a.offset_);
  f(a.col_cost_); f(a.col_lower_); f(a.col_upper_);
  f(a.row_lower_); f(a.row_upper_); f(a.integrality_);
  auto& m = a.a_matrix_;
  f(m.format_); f(m.num_col_); f(m.num_row_);
  f(m.start_); f(m.p_end_); f(m.index_); f(m.value_);
  auto& s = a.scale_;
  f(s.strategy); f(s.has_scaling); f(s.num_col); f(s.num_row);
  f(s.cost); f(s.col); f(s.row); f(a.is_scaled_);
  f(a.cost_row_location_); f(a.has_infinite_cost_);
  f(a.fme_obj_col_);
  check(!a.hasMods(), "temporary LP modifications in checkpoint");
}

static void basis(File& f, HighsBasis& b) {
  f(b.valid); f(b.alien); f(b.useful); f(b.was_alien);
  f(b.debug_id); f(b.debug_update_count); f(b.debug_origin_name);
  f(b.col_status); f(b.row_status);
}

static void options(File& f, HighsOptions& settings) {
  for (auto* option : settings.records) {
    std::string name = option->name;
    f(name);
    check(name == option->name, "option order " + name);
    switch (option->type) {
      case HighsOptionType::kBool:
        f(*static_cast<OptionRecordBool*>(option)->value); break;
      case HighsOptionType::kInt:
        f(*static_cast<OptionRecordInt*>(option)->value); break;
      case HighsOptionType::kDouble:
        f(*static_cast<OptionRecordDouble*>(option)->value); break;
      case HighsOptionType::kString:
        f(*static_cast<OptionRecordString*>(option)->value); break;
    }
  }
}

static std::string visit(unsigned i) {
  return folder + "/" + std::to_string(i);
}
static std::string frame() {
  return visit(step) + "." + std::to_string(call);
}

void parent(HighsInt level, const Highs& solver) {
  const char* path = std::getenv("LPIP_LAYER_CAPTURE");
  if (!path || selected || level || solver.getNumCol() != 4013) return;
  selected = true;
  folder = path;
  File f(folder + "/parent.bin", true);
  HighsLp a = solver.getLp();
  HighsBasis b = solver.getBasis();
  model(f, a);
  basis(f, b);
}

Visit::Visit(HighsInt level, unsigned ordinal, const Highs& solver) {
  if (!selected || level || solver.getNumCol() != 4013 || ordinal > 2) return;
  enabled_ = true;
  capturing = true;
  step = ordinal;
  call = 0;
  if (!pending) batch = 0;
  pending = false;
  first = true;
  trace = std::fopen((visit(step) + ".trace").c_str(), "w");
  check(trace != nullptr, "open trace");
}

Visit::~Visit() {
  if (!enabled_) return;
  const int done = step;
  check(std::fclose(trace) == 0, "close trace");
  trace = nullptr;
  capturing = false;
  step = 0;
  std::ofstream count(visit(done) + ".calls");
  count << call << '\n';
  check(bool(count), "write call count");
  count.close();
  if (done == 2) std::exit(0);
}

bool begin_transition(HighsInt level, unsigned ordinal, const Highs& solver) {
  if (!selected || level || ordinal != 2 || solver.getNumCol() != 4013)
    return false;
  capturing = true;
  pending = true;
  step = ordinal;
  call = 0;
  batch = 0;
  return true;
}

void end_transition() { capturing = false; }

void bounds(HighsInt count, const HighsInt* col, const double* lo,
            const double* up) {
  if (!capturing) return;
  File f(frame() + ".delta." + std::to_string(batch++), true);
  std::vector<HighsInt> columns(col, col + count);
  std::vector<double> lower(lo, lo + count), upper(up, up + count);
  f(columns); f(lower); f(upper);
}

void before(const Highs& solver) {
  if (!trace) return;
  layer_dual::problem(solver);
  first = true;
  std::fprintf(trace, "call %d\n", call);
  if (!capturing) return;
  File f(frame() + ".bin", true);
  HighsOptions settings = solver.getOptions();
  HighsLp a = solver.getLp();
  HighsBasis b = solver.getBasis();
  f(batch); options(f, settings); model(f, a); basis(f, b);
}

void after(const Highs& solver) {
  if (!trace) return;
  layer_dual::terminal(solver);
  const auto& inf = solver.getInfo();
  const auto& point = solver.getSolution();
  std::fprintf(trace, "terminal %d %lld %a %a %a\n",
               int(solver.getModelStatus()),
               (long long)inf.simplex_iteration_count, inf.objective_function_value,
               inf.max_primal_infeasibility, inf.max_dual_infeasibility);
  const auto write = [](const char* key, const std::vector<double>& values) {
    std::fputs(key, trace);
    for (double v : values) std::fprintf(trace, " %a", v);
    std::fputc('\n', trace);
  };
  write("columns", point.col_value);
  write("prices", point.row_dual);
  ++call;
  batch = 0;
}

bool first_iteration(HEkk& solver) {
  if (!trace || !first) return false;
  first = false;
  if (mutate && step == 2)
    std::fill(solver.dual_edge_weight_.begin(), solver.dual_edge_weight_.end(), 1.);
  const auto write = [](const char* key, const std::vector<double>& values) {
    std::fputs(key, trace);
    for (double v : values) std::fprintf(trace, " %a", v);
    std::fputc('\n', trace);
  };
  std::fputs("basics", trace);
  for (HighsInt j : solver.basis_.basicIndex_)
    std::fprintf(trace, " %lld", (long long)j);
  std::fputc('\n', trace);
  write("weights", solver.dual_edge_weight_);
  write("working-costs", solver.info_.workCost_);
  write("working-values", solver.info_.baseValue_);
  write("reduced-costs", solver.info_.workDual_);
  return true;
}

void replay(const std::string& fixture, const std::string& output, bool mutation) {
  folder = fixture;
  mutate = mutation;
  HighsProfiling profiling;
  Highs solver;
  HighsLp parent;
  HighsBasis parent_basis;
  File saved(folder + "/parent.bin", false);
  model(saved, parent);
  basis(saved, parent_basis);

  for (step = 1; step <= 2; ++step) {
    int calls = 0;
    std::ifstream count(visit(step) + ".calls");
    check(bool(count >> calls) && calls > 0, "missing checkpoint calls");
    trace = std::fopen((output + "/" + std::to_string(step) + ".trace").c_str(), "w");
    check(trace != nullptr, "open restore trace");
    for (call = 0; call < calls;) {
      HighsOptions settings;
      HighsLp expected;
      HighsBasis expected_basis;
      int deltas = 0;
      File lp(frame() + ".bin", false);
      lp(deltas); options(lp, settings); model(lp, expected); basis(lp, expected_basis);
      check(solver.passOptions(settings) == HighsStatus::kOk, "restore options");
      if (step == 1 && call == 0) {
        check(solver.initializeMultiThreading() == HighsStatus::kOk, "restore scheduler");
        solver.initializeProfiling(&profiling);
        check(solver.passModel(parent) == HighsStatus::kOk, "restore LP");
        if (parent_basis.valid)
          check(solver.setBasis(parent_basis) == HighsStatus::kOk, "restore public basis");
        check(solver.changeColsBounds(0, parent.num_col_ - 1, expected.col_lower_.data(),
                                      expected.col_upper_.data()) == HighsStatus::kOk,
              "restore initial domain");
      }
      for (int i = 0; i < deltas; ++i) {
        File d(frame() + ".delta." + std::to_string(i), false);
        std::vector<HighsInt> col;
        std::vector<double> lower, upper;
        d(col); d(lower); d(upper);
        check(col.size() == lower.size() && col.size() == upper.size(), "bound delta shape");
        check(solver.changeColsBounds(col.size(), col.data(), lower.data(), upper.data()) ==
              HighsStatus::kOk, "restore incremental changes");
      }
      check(solver.getLp().equalButForNames(expected),
            "LP input mismatch at " + frame());
      check(solver.getBasis().col_status == expected_basis.col_status &&
            solver.getBasis().row_status == expected_basis.row_status &&
            solver.getBasis().valid == expected_basis.valid, "basis input mismatch at " + frame());
      before(solver);
      check(solver.optimizeLp() != HighsStatus::kError, "restore solve");
      after(solver);
    }
    check(std::fclose(trace) == 0, "close restore trace");
    trace = nullptr;
  }
  solver.clearProfiling();
}

void replay_cold(const std::string& fixture, const std::string& output) {
  HighsOptions settings;
  HighsLp lp;
  HighsBasis unused;
  int deltas = 0;
  File child(fixture + "/2.0.bin", false);
  child(deltas); options(child, settings); model(child, lp); basis(child, unused);
  HighsProfiling profiling;
  Highs solver;
  check(solver.passOptions(settings) == HighsStatus::kOk, "cold options");
  check(solver.initializeMultiThreading() == HighsStatus::kOk, "cold scheduler");
  solver.initializeProfiling(&profiling);
  check(solver.passModel(lp) == HighsStatus::kOk, "cold LP");
  trace = std::fopen((output + "/2.trace").c_str(), "w");
  check(trace != nullptr, "open cold trace");
  step = 2;
  call = 0;
  mutate = false;
  before(solver);
  check(solver.optimizeLp() != HighsStatus::kError, "cold solve");
  after(solver);
  check(std::fclose(trace) == 0, "close cold trace");
  trace = nullptr;
  solver.clearProfiling();
}
}
