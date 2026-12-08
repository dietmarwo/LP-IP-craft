// Test-only binary tape for the pinned 32-bit little-endian reference.
#ifndef LPIP_LAYER_FACTOR_TAPE_HPP
#define LPIP_LAYER_FACTOR_TAPE_HPP
#include "reference.hpp"
#include "util/HFactor.h"
#include <cstdint>
#include <cstdlib>
#include <cstring>

namespace layer_factor {
inline FILE* stream() {
  static FILE* file = [] {
    const char* path = std::getenv("LPIP_LAYER_FACTOR_TAPE");
    FILE* result = path ? std::fopen(path, "wb") : nullptr;
    if (path && !result) std::abort();
    return result;
  }();
  return layer_reference::trace ? file : nullptr;
}
template<class T> void write(FILE* f, const T& value) {
  if (std::fwrite(&value, sizeof(T), 1, f) != 1) std::abort();
}
template<class T> void vec(FILE* f, const std::vector<T>& data) {
  write(f, uint64_t(data.size()));
  if (!data.empty() && std::fwrite(data.data(), sizeof(T), data.size(), f) != data.size())
    std::abort();
}
template<class T> uint64_t bits(T x) {
  uint64_t value = 0;
  std::memcpy(&value, &x, sizeof(T));
  return value;
}
inline void mix(uint64_t& acc, uint64_t x) { acc = (acc ^ x) * 1099511628211ULL; }
template<class T> void hash(uint64_t& acc, const std::vector<T>& values) {
  mix(acc, values.size());
  for (T x : values) mix(acc, bits(x));
}
template<class Arg> void factor_fields(const InvertibleRepresentation& s, Arg f) {
  f(s.l_pivot_index); f(s.l_pivot_lookup); f(s.l_start); f(s.l_index); f(s.l_value);
  f(s.lr_start); f(s.lr_index); f(s.lr_value);
  f(s.u_pivot_lookup); f(s.u_pivot_index); f(s.u_pivot_value);
  f(s.u_start); f(s.u_last_p); f(s.u_index); f(s.u_value);
  f(s.ur_start); f(s.ur_lastp); f(s.ur_space); f(s.ur_index); f(s.ur_value);
  f(s.pf_start); f(s.pf_index); f(s.pf_value); f(s.pf_pivot_index); f(s.pf_pivot_value);
}
struct VectorWriter {
  FILE* file;
  template<class T> void operator()(const std::vector<T>& values) const {
    vec(file, values);
  }
};
struct VectorHasher {
  uint64_t* hash_value;
  template<class T> void operator()(const std::vector<T>& values) const {
    hash(*hash_value, values);
  }
};
inline void checkpoint(const HFactor& factor, HighsInt mode, const HighsInt* basic,
                       HighsInt rows, HighsInt entries, bool reinversion,
                       double ticks, HighsInt deficiency) {
  FILE* f = stream(); if (!f) return;
  write(f, 'I'); write(f, int32_t(mode)); write(f, int32_t(rows));
  write(f, int32_t(entries)); write(f, uint8_t(reinversion));
  write(f, ticks); write(f, int32_t(deficiency));
  vec(f, std::vector<HighsInt>(basic, basic + rows));
  factor_fields(factor.getInvert(), VectorWriter{f});
}
inline void build_input(HighsInt cols, HighsInt rows, HighsInt count,
                        const HighsInt* basic, const HighsInt* start,
                        const HighsInt* index, const double* value,
                        double threshold, double tolerance, bool use_refactor) {
  FILE* f = stream(); if (!f) return;
  static_assert(sizeof(HighsInt) == sizeof(int32_t), "factor tape uses 32-bit indices");
  write(f, 'A'); write(f, int32_t(cols)); write(f, int32_t(rows));
  write(f, threshold); write(f, tolerance); write(f, uint8_t(use_refactor));
  vec(f, std::vector<HighsInt>(basic, basic + count));
  vec(f, std::vector<HighsInt>(start, start + cols + 1));
  vec(f, std::vector<HighsInt>(index, index + start[cols]));
  vec(f, std::vector<double>(value, value + start[cols]));
}
inline void before_vector(char direction, const HVector& v, double density) {
  FILE* f = stream(); if (!f) return;
  write(f, direction); write(f, density); write(f, int32_t(v.count));
  write(f, uint8_t(v.packFlag)); write(f, v.synthetic_tick);
  if (v.count >= 0) vec(f, std::vector<HighsInt>(v.index.begin(), v.index.begin() + v.count));
  std::vector<int32_t> indices;
  std::vector<double> values;
  for (size_t i = 0; i < v.array.size(); ++i) {
    if (bits(v.array[i])) {
      indices.push_back(i);
      values.push_back(v.array[i]);
    }
  }
  vec(f, indices); vec(f, values);
  vec(f, std::vector<HighsInt>(v.packIndex.begin(), v.packIndex.begin() + v.packCount));
  vec(f, std::vector<double>(v.packValue.begin(), v.packValue.begin() + v.packCount));
}
inline void after_vector(const HVector& v) {
  FILE* f = stream(); if (!f) return;
  write(f, int32_t(v.count)); write(f, v.synthetic_tick);
  uint64_t sig = 14695981039346656037ULL;
  hash(sig, v.array);
  for (int i = 0; i < v.count; ++i) mix(sig, bits(v.index[i]));
  write(f, sig);
  write(f, int32_t(v.packCount));
  if (!v.packFlag && v.packCount > 0) {
    sig = 14695981039346656037ULL;
    for (int i = 0; i < v.packCount; ++i) {
      mix(sig, bits(v.packIndex[i]));
      mix(sig, bits(v.packValue[i]));
    }
    write(f, sig);
  } else {
    write(f, uint64_t(0));
  }
}
inline void after_update(const HFactor& factor, const HVector& aq, const HVector& ep,
                         HighsInt row, HighsInt entries) {
  FILE* f = stream(); if (!f) return;
  write(f, 'U'); write(f, int32_t(row)); write(f, aq.array[row]);
  for (const HVector* v : {&aq, &ep}) {
    vec(f, std::vector<HighsInt>(v->packIndex.begin(), v->packIndex.begin() + v->packCount));
    vec(f, std::vector<double>(v->packValue.begin(), v->packValue.begin() + v->packCount));
  }
  write(f, int32_t(entries));
  uint64_t sig = 14695981039346656037ULL;
  auto state = factor.getInvert();
  // Reserved row slots and discarded rows retain data from earlier inversions.
  // Compare the allocation layout and the entries that triangular solves read.
  auto index = std::move(state.ur_index);
  auto value = std::move(state.ur_value);
  state.ur_index.resize(index.size());
  state.ur_value.resize(value.size());
  for (size_t j = 0; j < state.u_pivot_index.size(); ++j) {
    if (state.u_pivot_index[j] < 0) continue;
    for (HighsInt p = state.ur_start[j]; p < state.ur_lastp[j]; ++p) {
      state.ur_index[p] = index[p];
      state.ur_value[p] = value[p];
    }
  }
  factor_fields(state, VectorHasher{&sig});
  write(f, sig);
}
inline void clock_add(double column, double edge) {
  FILE* f = stream(); if (!f) return;
  write(f, 'W'); write(f, column); write(f, edge);
}
inline void clock_check(HighsInt iteration, HighsInt updates, HighsInt limit,
                        double build, double total, HighsInt reason) {
  FILE* f = stream(); if (!f) return;
  write(f, 'C'); write(f, int32_t(iteration)); write(f, int32_t(updates));
  write(f, int32_t(limit)); write(f, build); write(f, total); write(f, int32_t(reason));
}
}
#endif
