use anyhow::{Result, ensure};
use math_core::{LatexToMathML, MathCoreConfig, MathDisplay, MaxExpansions};
use serde::Deserialize;

const MAX_FORMULAS: usize = 128;
const MAX_LATEX_BYTES: usize = 4096;
const MAX_LATEX_MARKERS: usize = 192;
const MAX_MATHML_BYTES: usize = 64 * 1024;
const MAX_BATCH_MATHML_BYTES: usize = 512 * 1024;

#[derive(Deserialize)]
pub(crate) struct Formula {
    latex: String,
    display: bool,
}

pub(crate) fn render(formulas: &[Formula]) -> Result<Vec<Option<String>>> {
    ensure!(
        formulas.len() <= MAX_FORMULAS,
        "Too many equations to preview at once"
    );
    let converter = LatexToMathML::new(
        MathCoreConfig {
            // Preview supports built-in commands. Document-defined macros could grow
            // the parser's nesting beyond the bounds checked against the source.
            max_expansions: MaxExpansions(0),
            ..Default::default()
        },
        Vec::new(),
    )
    .map_err(|_| anyhow::anyhow!("Could not initialize the math renderer"))?;
    let mut remaining = MAX_BATCH_MATHML_BYTES;

    Ok(formulas
        .iter()
        .map(|formula| {
            let latex = formula.latex.trim();
            if remaining == 0 || latex.is_empty() || latex.len() > MAX_LATEX_BYTES {
                return None;
            }
            // Braces, commands, and scripts can add recursive parser frames.
            let markers = latex
                .bytes()
                .filter(|byte| matches!(byte, b'{' | b'\\' | b'^' | b'_'))
                .count();
            if markers > MAX_LATEX_MARKERS {
                return None;
            }
            let display = if formula.display {
                MathDisplay::Block
            } else {
                MathDisplay::Inline
            };
            let mathml = converter
                .convert_with_local_state(latex, display)
                .ok()?
                .mathml;
            if mathml.len() > MAX_MATHML_BYTES || mathml.len() > remaining {
                return None;
            }
            remaining -= mathml.len();
            Some(mathml)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_fraction_and_falls_back_per_equation() -> Result<()> {
        let formulas = [
            Formula {
                latex: r"\text{Accuracy} = \frac{\text{Total Correct Predictions}}{\text{Total Number of Predictions}}".into(),
                display: true,
            },
            Formula { latex: r"x^2 + \sqrt{y}".into(), display: false },
            Formula { latex: r"\frac{broken".into(), display: true },
            Formula { latex: "x".repeat(MAX_LATEX_BYTES + 1), display: false },
            Formula { latex: r"\newcommand{\demo}{x}\demo".into(), display: false },
        ];
        let rendered = render(&formulas)?;
        let [Some(display), Some(inline), None, None, None] = rendered.as_slice() else {
            panic!("expected independent formula results: {rendered:?}");
        };
        assert!(display.starts_with(r#"<math display="block">"#));
        assert!(display.contains("<mfrac"), "{display}");
        assert!(
            display.contains("Correct") && display.contains("Predictions"),
            "{display}"
        );
        assert!(inline.contains("<msup>") && inline.contains("<msqrt>"));
        assert!(!inline.contains(r#"display="block""#));
        Ok(())
    }
}
