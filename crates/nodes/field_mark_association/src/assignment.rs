use linear_sum_assignment::{AssignmentSolver, Objective};
use ndarray::Array2;

/// Give each detection a zero-score option to remain unmatched. Exclude each winning match in
/// turn to test for ambiguity. Reject an ambiguous assignment as a whole.
pub(crate) fn unique_assignment(
    benefits: &mut Array2<f64>,
    landmarks: usize,
    score_ratio: f32,
) -> Option<Vec<(usize, usize)>> {
    best_assignment(benefits, landmarks, Some(score_ratio))
}

pub(crate) fn best_assignment(
    benefits: &mut Array2<f64>,
    landmarks: usize,
    score_ratio: Option<f32>,
) -> Option<Vec<(usize, usize)>> {
    let mut assignment = AssignmentSolver::new(benefits.dim());
    let columns = assignment
        .solve(benefits.view(), Objective::Maximize)
        .ok()?;
    let pairs = columns
        .iter()
        .enumerate()
        .filter_map(|(row, column)| {
            let column = (*column)?;
            (column < landmarks && benefits[(row, column)] > 0.0).then_some((row, column))
        })
        .collect::<Vec<_>>();
    let Some(score_ratio) = score_ratio else {
        return Some(pairs);
    };
    let score = pairs.iter().map(|&pair| benefits[pair]).sum::<f64>();
    let minimum_loss = 1.0 - 1.0 / f64::from(score_ratio);
    for &(row, column) in &pairs {
        let saved = benefits[(row, column)];
        benefits[(row, column)] = 0.0;
        let alternative = assignment
            .solve(benefits.view(), Objective::Maximize)
            .ok()?;
        let alternative_score = alternative
            .iter()
            .enumerate()
            .filter_map(|(r, c)| c.map(|c| benefits[(r, c)]))
            .sum::<f64>();
        benefits[(row, column)] = saved;
        if score - alternative_score <= saved * minimum_loss {
            return None;
        }
    }
    Some(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_matches_do_not_hide_a_small_unique_match() {
        let mut benefits = Array2::zeros((6, 12));
        benefits.diag_mut().fill(0.95);
        benefits[(5, 5)] = 1e-7;
        assert_eq!(
            unique_assignment(&mut benefits, 6, 1.05),
            Some((0..6).map(|i| (i, i)).collect())
        );
    }
}
