// Test-only trace of retained records from HPresolveInitialSweep.
#ifndef LPIP_LAYER_SWEEP_TAPE_HPP
#define LPIP_LAYER_SWEEP_TAPE_HPP
#include "factor_tape.hpp"

namespace layer_sweep {
extern FILE* trace;
using layer_factor::vec;
using layer_factor::write;

inline void fixed(HighsInt col, double value, double cost) {
  if (!trace) return;
  write(trace, 'F');
  write(trace, col);
  write(trace, value);
  write(trace, cost);
}
inline void redundant(HighsInt row) {
  if (!trace) return;
  write(trace, 'R');
  write(trace, row);
}
inline void singleton(HighsInt row, HighsInt col, const double value,
                      const bool lower, const bool upper) {
  if (!trace) return;
  write(trace, 'S');
  write(trace, row);
  write(trace, col);
  write(trace, value);
  write(trace, uint8_t(lower));
  write(trace, uint8_t(upper));
}

inline FILE* rule_trace() {
  static FILE* stream = [] {
    const char* path = std::getenv("LPIP_LAYER_PRESOLVE_RULES");
    return path ? std::fopen(path, "w") : nullptr;
  }();
  return stream;
}
}
#endif
