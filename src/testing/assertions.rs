use crate::value::{Value, ValueKind};

#[derive(Clone)]
pub struct TestAssertionError {
    pub message: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

impl std::fmt::Debug for TestAssertionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(expected) = &self.expected {
            writeln!(f, "Expected: {}", expected)?;
        }
        if let Some(actual) = &self.actual {
            writeln!(f, "Actual: {}", actual)?;
        }
        Ok(())
    }
}

impl std::fmt::Display for TestAssertionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

pub fn assert_values_equal(expected: &Value, actual: &Value) -> Result<(), TestAssertionError> {
    if expected == actual {
        Ok(())
    } else {
        Err(TestAssertionError {
            message: format!("Values not equal: {:?} vs {:?}", expected, actual),
            expected: Some(format!("{:?}", expected)),
            actual: Some(format!("{:?}", actual)),
        })
    }
}

pub fn assert_value_is_number(value: &Value) -> Result<(), TestAssertionError> {
    match (value).kind() {
        ValueKind::Number(_) => Ok(()),
        _ => Err(TestAssertionError {
            message: format!("Expected number but got {:?}", value),
            expected: Some("number".to_string()),
            actual: Some(format!("{:?}", value)),
        }),
    }
}

pub fn assert_value_is_text(value: &Value) -> Result<(), TestAssertionError> {
    match (value).kind() {
        ValueKind::Text(_) => Ok(()),
        _ => Err(TestAssertionError {
            message: format!("Expected text but got {:?}", value),
            expected: Some("text".to_string()),
            actual: Some(format!("{:?}", value)),
        }),
    }
}

pub fn assert_value_is_list(value: &Value) -> Result<(), TestAssertionError> {
    match (value).kind() {
        ValueKind::List(_) => Ok(()),
        _ => Err(TestAssertionError {
            message: format!("Expected list but got {:?}", value),
            expected: Some("list".to_string()),
            actual: Some(format!("{:?}", value)),
        }),
    }
}

pub fn assert_value_is_yes_no(value: &Value) -> Result<(), TestAssertionError> {
    match (value).kind() {
        ValueKind::YesNo(_) => Ok(()),
        _ => Err(TestAssertionError {
            message: format!("Expected yes/no but got {:?}", value),
            expected: Some("yes/no".to_string()),
            actual: Some(format!("{:?}", value)),
        }),
    }
}

pub fn assert_value_is_record(value: &Value) -> Result<(), TestAssertionError> {
    match (value).kind() {
        ValueKind::Record(_) => Ok(()),
        _ => Err(TestAssertionError {
            message: format!("Expected record but got {:?}", value),
            expected: Some("record".to_string()),
            actual: Some(format!("{:?}", value)),
        }),
    }
}

pub fn assert_list_length(list: &Value, expected: usize) -> Result<(), TestAssertionError> {
    match (list).kind() {
        ValueKind::List(items) => {
            if items.len() == expected {
                Ok(())
            } else {
                Err(TestAssertionError {
                    message: format!("Expected list length {} but got {}", expected, items.len()),
                    expected: Some(expected.to_string()),
                    actual: Some(items.len().to_string()),
                })
            }
        }
        _ => Err(TestAssertionError {
            message: format!("Expected list but got {:?}", list),
            expected: Some("list".to_string()),
            actual: Some(format!("{:?}", list)),
        }),
    }
}

pub fn assert_text_contains(text: &str, substring: &str) -> Result<(), TestAssertionError> {
    if text.contains(substring) {
        Ok(())
    } else {
        Err(TestAssertionError {
            message: format!("Text '{}' does not contain '{}'", text, substring),
            expected: Some(format!("Contains '{}'", substring)),
            actual: Some(text.to_string()),
        })
    }
}

pub fn assert_text_matches(text: &str, pattern: &str) -> Result<(), TestAssertionError> {
    let re = match regex::Regex::new(pattern) {
        Ok(re) => re,
        Err(invalid) => {
            // A pattern that will not compile is not a pattern that did not
            // match. Reporting it under the "does not match" message would make
            // a typo in the *test* indistinguishable from a failure of the
            // *program*, and the test would sit there passing over a string it
            // never actually matched.
            return Err(TestAssertionError {
                message: format!(
                    "Pattern '{}' is not a valid expression: {}",
                    pattern, invalid
                ),
                expected: Some(format!("A valid expression, got '{}'", pattern)),
                actual: Some(text.to_string()),
            });
        }
    };

    if re.is_match(text) {
        Ok(())
    } else {
        Err(TestAssertionError {
            message: format!("Text '{}' does not match pattern '{}'", text, pattern),
            expected: Some(format!("Matches '{}'", pattern)),
            actual: Some(text.to_string()),
        })
    }
}

pub fn assert_number_in_range(value: f64, min: f64, max: f64) -> Result<(), TestAssertionError> {
    if value >= min && value <= max {
        Ok(())
    } else {
        Err(TestAssertionError {
            message: format!("Number {} is not in range [{}, {}]", value, min, max),
            expected: Some(format!("[{}, {}]", min, max)),
            actual: Some(value.to_string()),
        })
    }
}

pub fn assert_throws<F>(mut f: F) -> Result<(), TestAssertionError>
where
    F: FnMut(),
{
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut f));

    match result {
        Err(_) => Ok(()),
        Ok(_) => Err(TestAssertionError {
            message: "Expected to throw but did not".to_string(),
            expected: Some("panic".to_string()),
            actual: Some("no panic".to_string()),
        }),
    }
}
