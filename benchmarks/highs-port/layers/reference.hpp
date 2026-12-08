#ifndef LPIP_LAYER_REFERENCE_HPP
#define LPIP_LAYER_REFERENCE_HPP

#include "Highs.h"

namespace layer_reference {
extern thread_local int step;
extern thread_local FILE* trace;
extern bool mutate;

class Visit {
 public:
  Visit(HighsInt level, unsigned ordinal, const Highs& solver);
  ~Visit();

 private:
  bool enabled_ = false;
};

void parent(HighsInt level, const Highs& solver);
bool begin_transition(HighsInt level, unsigned ordinal, const Highs& solver);
void end_transition();
void bounds(HighsInt count, const HighsInt* columns, const double* lower,
            const double* upper);
void before(const Highs& solver);
void after(const Highs& solver);
bool first_iteration(HEkk& solver);
void replay(const std::string& fixture, const std::string& output, bool mutation);
void replay_cold(const std::string& fixture, const std::string& output);
}
#endif
