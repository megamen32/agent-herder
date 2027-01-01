use super::Place;

/// Pure: remove the member who returned an item while keeping every other route place.
pub(super) fn skip_returned_member(route: Vec<Place>, returned_by: Option<&str>) -> Vec<Place> {
    let Some(returned_by) = returned_by else {
        return route;
    };
    route
        .into_iter()
        .filter_map(|mut place| {
            if place.members.is_empty() {
                return Some(place);
            }
            place.members.retain(|member| member != returned_by);
            (!place.members.is_empty()).then_some(place)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(instance: &str, model: &str) -> Place {
        Place {
            instance: instance.into(),
            model: Some(model.into()),
            members: vec![],
        }
    }

    fn members(names: &[&str]) -> Place {
        Place {
            instance: String::new(),
            model: None,
            members: names.iter().map(|name| (*name).into()).collect(),
        }
    }

    #[test]
    fn returned_member_is_skipped_when_another_route_place_is_free() {
        let route = vec![members(&["author", "other"]), model("worker", "glm")];

        let chosen = skip_returned_member(route, Some("author"));

        assert_eq!(chosen, vec![members(&["other"]), model("worker", "glm")]);
    }

    #[test]
    fn a_route_without_a_returned_member_stays_unchanged() {
        let route = vec![members(&["author"]), model("worker", "glm")];

        assert_eq!(skip_returned_member(route.clone(), None), route);
        assert_eq!(skip_returned_member(route.clone(), Some("unknown")), route);
    }
}
