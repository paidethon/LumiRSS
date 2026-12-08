use std::collections::{BTreeMap, BTreeSet};

use crate::agent::FencedStoreView;
use crate::error::LumiResult;
use crate::models::{
    AgentProposalState, KnowledgeEdge, KnowledgeEntity, KnowledgeGraphSnapshot, TopicClusterView,
};

use super::{cosine, sha256, tfidf_vectors, TermVector};

const METHOD: &str = "tfidf_cosine_labelprop_v1";
const K: usize = 8;
const MAX_ITER: usize = 24;
const MAX_ENTITIES: usize = 2_000;

pub fn get_knowledge_graph(view: &FencedStoreView<'_>) -> LumiResult<KnowledgeGraphSnapshot> {
    let mut entities = view.list_knowledge_entities()?;
    entities.sort_by(|a, b| a.id.cmp(&b.id));
    let ids: BTreeSet<_> = entities.iter().map(|entity| entity.id.as_str()).collect();
    let mut edges = view.list_knowledge_edges()?;
    edges.retain(|edge| {
        ids.contains(edge.from_entity_id.as_str()) && ids.contains(edge.to_entity_id.as_str())
    });
    edges.sort_by(|a, b| a.id.cmp(&b.id));

    let mut clusters = view.list_latest_topic_clusters()?;
    let stale_clusters = clusters.iter().any(|cluster| {
        cluster
            .entity_ids
            .iter()
            .any(|id| !ids.contains(id.as_str()))
    });
    if entities.is_empty() {
        clusters.clear();
    } else if clusters.is_empty() || stale_clusters {
        clusters = cluster_topics(&entities, &edges);
        let params_hash = sha256(format!("k={K};iter={MAX_ITER};min_size=2_if_n_lt_6_else_3"));
        let corpus_hash = sha256(serde_json::to_vec(&(&entities, &edges))?);
        view.save_topic_clusters(
            METHOD,
            &params_hash,
            &corpus_hash,
            entities.len(),
            &clusters,
        )?;
    }
    clusters.sort_by(|a, b| a.cluster_id.cmp(&b.cluster_id));
    let mut notes = view.list_synthesis_notes()?;
    notes.sort_by(|a, b| a.id.cmp(&b.id));
    let mut proposals = view.list_agent_proposals(Some(AgentProposalState::NeedsConfirmation))?;
    proposals.retain(|proposal| proposal.state == AgentProposalState::NeedsConfirmation);
    Ok(KnowledgeGraphSnapshot {
        entities,
        edges,
        notes,
        clusters,
        proposals,
        head_seq: view.head_seq()?,
    })
}

pub fn cluster_topics(
    entities: &[KnowledgeEntity],
    edges: &[KnowledgeEdge],
) -> Vec<TopicClusterView> {
    let mut unique = BTreeMap::new();
    for entity in entities {
        unique.entry(entity.id.as_str()).or_insert(entity);
    }
    let min_size = if unique.len() < 6 { 2 } else { 3 };
    let entities: Vec<_> = unique.into_values().take(MAX_ENTITIES).collect();
    if entities.len() < min_size {
        return Vec::new();
    }
    let positions: BTreeMap<_, _> = entities
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.as_str(), i))
        .collect();

    let texts: Vec<_> = entities
        .iter()
        .map(|entity| {
            format!(
                "{} {} {} {}",
                entity.canonical_name,
                entity.canonical_name,
                entity.aliases.join(" "),
                entity.description
            )
        })
        .collect();
    let vectors = tfidf_vectors(texts.iter().map(String::as_str), 64);
    let mut postings = BTreeMap::<&str, Vec<(usize, f64)>>::new();
    for (i, vector) in vectors.iter().enumerate() {
        for (term, weight) in vector {
            postings.entry(term).or_default().push((i, *weight));
        }
    }

    let mut links = vec![BTreeMap::<usize, f64>::new(); entities.len()];
    for edge in edges {
        let (Some(&from), Some(&to)) = (
            positions.get(edge.from_entity_id.as_str()),
            positions.get(edge.to_entity_id.as_str()),
        ) else {
            continue;
        };
        if from != to && edge.strength_milli > 0 {
            let weight = 0.8 * f64::from(edge.strength_milli.min(1_000)) / 1_000.0;
            update_weight(&mut links[from], to, weight);
            update_weight(&mut links[to], from, weight);
        }
    }
    let mut neighbors = vec![BTreeMap::new(); entities.len()];
    // An inverted index avoids comparing pairs with no terms or explicit edges in common.
    for (i, vector) in vectors.iter().enumerate() {
        let mut weights = BTreeMap::<usize, f64>::new();
        for (term, weight) in vector {
            for &(other, coefficient) in &postings[term.as_str()] {
                if other != i {
                    *weights.entry(other).or_default() += coefficient * weight;
                }
            }
        }
        weights.retain(|_, similarity| *similarity >= 0.12);
        for (&other, &weight) in &links[i] {
            update_weight(&mut weights, other, weight);
        }
        let mut ranked: Vec<_> = weights.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (j, weight) in ranked.into_iter().take(K) {
            neighbors[i].insert(j, weight);
            neighbors[j].insert(i, weight);
        }
    }

    let mut labels: Vec<_> = (0..entities.len()).collect();
    for _ in 0..MAX_ITER {
        let mut changed = false;
        // In-place propagation in stable ID order prevents a two-node label swap each round.
        for (i, neighbors) in neighbors.iter().enumerate() {
            let mut scores = BTreeMap::<usize, f64>::new();
            for (&other, &weight) in neighbors {
                *scores.entry(labels[other]).or_default() += weight;
            }
            let old = labels[i];
            let mut best = old;
            let mut best_score = scores.get(&old).copied().unwrap_or(0.0);
            for (label, score) in scores {
                if score > best_score {
                    best = label;
                    best_score = score;
                }
            }
            labels[i] = best;
            changed |= old != best;
        }
        if !changed {
            break;
        }
    }
    let mut groups = BTreeMap::<usize, Vec<usize>>::new();
    for (member, label) in labels.iter().copied().enumerate() {
        groups.entry(label).or_default().push(member);
    }
    let mut clusters = Vec::new();
    for (label, members) in groups {
        if members.len() < min_size {
            continue;
        }
        let ids: Vec<_> = members
            .iter()
            .map(|&index| entities[index].id.clone())
            .collect();
        let representative = members
            .iter()
            .copied()
            .max_by(|&a, &b| {
                let centrality = |node: usize| {
                    neighbors[node]
                        .iter()
                        .filter(|(other, _)| labels[**other] == label)
                        .map(|(_, score)| *score)
                        .sum::<f64>()
                };
                centrality(a)
                    .total_cmp(&centrality(b))
                    .then_with(|| b.cmp(&a))
            })
            .unwrap_or(members[0]);
        clusters.push(TopicClusterView {
            cluster_id: sha256(ids.join("\0"))[..16].to_owned(),
            label: entities[representative].canonical_name.clone(),
            entity_ids: ids,
            cohesion: cohesion(&members, &labels, label, &vectors, &links),
            size: members.len(),
        });
    }
    clusters.sort_by(|a, b| a.cluster_id.cmp(&b.cluster_id));
    clusters
}

fn update_weight(weights: &mut BTreeMap<usize, f64>, other: usize, value: f64) {
    let slot = weights.entry(other).or_default();
    *slot = slot.max(value);
}

fn cohesion(
    members: &[usize],
    labels: &[usize],
    label: usize,
    vectors: &[TermVector],
    links: &[BTreeMap<usize, f64>],
) -> f64 {
    // Sum of all pairwise cosine similarities via the squared length of the vector sum.
    let mut sum = BTreeMap::<&str, f64>::new();
    let mut norm_sq = 0.0;
    let mut edge_bonus = 0.0;
    for &i in members {
        for (term, weight) in &vectors[i] {
            *sum.entry(term).or_default() += weight;
            norm_sq += weight * weight;
        }
        for (&j, &weight) in links[i].range((i + 1)..) {
            if labels[j] == label {
                edge_bonus += (weight - cosine(&vectors[i], &vectors[j])).max(0.0);
            }
        }
    }
    let total =
        ((sum.values().map(|weight| weight * weight).sum::<f64>() - norm_sq) / 2.0) + edge_bonus;
    let pairs = members.len() * (members.len() - 1) / 2;
    (total / pairs as f64).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{KnowledgeEntityKind, KnowledgeRelation};

    fn entity(id: &str, name: &str, description: &str) -> KnowledgeEntity {
        KnowledgeEntity {
            id: id.into(),
            entity_kind: KnowledgeEntityKind::Concept,
            canonical_name: name.into(),
            name_norm: name.to_lowercase(),
            aliases: Vec::new(),
            description: description.into(),
            updated_hlc: 0,
        }
    }

    #[test]
    fn clusters_are_order_independent_and_contain_no_singletons() {
        let mut rows = vec![
            entity("a", "Bee pollination", "colonies bees flowers"),
            entity("b", "Flower pollination", "colonies bees flowers"),
            entity("c", "Maritime navigation", "sailors"),
            entity("d", "Harbors", "trading"),
            entity("e", "Sourdough", "starter"),
        ];
        let edge = KnowledgeEdge {
            id: "edge".into(),
            relation: KnowledgeRelation::RelatedTo,
            from_entity_id: "c".into(),
            to_entity_id: "d".into(),
            strength_milli: 800,
            evidence: Vec::new(),
            updated_hlc: 0,
        };
        let edges = [edge];
        let first = cluster_topics(&rows, &edges);
        assert_eq!(first.len(), 2);
        assert!(first
            .iter()
            .all(|cluster| cluster.size == 2 && cluster.cohesion > 0.0));
        assert!(first
            .iter()
            .any(|cluster| cluster.cluster_id == sha256("a\0b")[..16]));
        rows.reverse();
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&cluster_topics(&rows, &edges)).unwrap()
        );
        rows.push(entity("f", "Ceramics", "glaze"));
        assert!(cluster_topics(&rows, &edges).is_empty());
    }
}
