#ifndef LPIP_LAYER_SEARCH_TRACE_HPP
#define LPIP_LAYER_SEARCH_TRACE_HPP
#include <cstdio>
#include <utility>
#include <vector>

#include "util/HighsInt.h"

class HighsPseudocost;
class HighsLp;

namespace layer_search {
extern FILE* trace;
extern bool capture_root_lp;
extern bool root_lp_seen;
extern bool warm_lp_seen;
extern int cut_lp_seen;
extern int top_level_submips;
extern HighsInt tableau_row;
extern int tableau_sign;
extern HighsInt path_row;
extern int path_sign;
bool presolve_bounds(HighsLp& model, double feasibility);
HighsInt rank_candidates(
    const HighsPseudocost& pseudocost,
    const std::vector<std::pair<HighsInt, double>>& fracints,
    std::vector<double>& upscore, std::vector<double>& downscore,
    std::vector<bool>& upscorereliable, std::vector<bool>& downscorereliable,
    const std::vector<HighsInt>& upnodes, const std::vector<HighsInt>& downnodes,
    double feasibility, double& minScore, bool final_selection);
}
#endif
