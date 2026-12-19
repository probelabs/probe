import { wrapToolWithEmitter } from '../probeTool.js';

function normalizeSkillName(name) {
  return typeof name === 'string' ? name.trim() : '';
}

export function createSkillToolInstances({ registry, activeSkills }) {
  const listSkillsTool = {
    execute: async (params = {}) => {
      const filter = typeof params.filter === 'string' ? params.filter.trim().toLowerCase() : '';
      const skills = (await registry.loadSkills()).filter((s) => !s.explicit);
      const filtered = filter
        ? skills.filter(
            (skill) =>
              skill.name.toLowerCase().includes(filter) ||
              (skill.description || '').toLowerCase().includes(filter)
          )
        : skills;

      if (!registry.read) {
        return { skills: filtered.map((s) => ({ name: s.name, description: s.description.slice(0, 400) })) };
      }
      const offset = params.offset ?? 0;
      return {
        skills: filtered.slice(offset, offset + 20).map((skill) => ({
          name: skill.name,
          description: skill.description.slice(0, 400)
        })),
        nextOffset: filtered.length > offset + 20 ? offset + 20 : null
      };
    }
  };

  const useSkillTool = {
    execute: async (params = {}) => {
      const rawName = normalizeSkillName(params.name);
      if (!rawName) {
        throw new Error('Skill name is required');
      }

      await registry.loadSkills();
      let skill = registry.getSkill(rawName);
      if (!skill) {
        skill = registry.getSkill(rawName.toLowerCase());
      }

      const bound = registry.activate && registry.getSkill(registry.activate) === skill;
      if (!skill || (skill.explicit && !bound)) {
        const available =
          registry
            .getSkills()
            .filter((s) => !s.explicit)
            .map((s) => s.name)
            .join(', ') || 'None';
        throw new Error(`Skill '${rawName}' not found. Available skills: ${available}`);
      }

      if (params.resource !== undefined) {
        if (!registry.read || (!bound && !activeSkills.has(skill.name)))
          throw new Error('Activate skill first');
        const text = await registry.read(skill, params.resource);
        const start = params.offset ?? 0;
        const content = text.slice(start, start + 16000);
        return {
          name: skill.name,
          resource: params.resource,
          content,
          nextOffset: start + content.length < text.length ? start + content.length : null
        };
      }
      if (bound) return { name: skill.name, active: true, resources: skill.resources.map((r) => r.name) };
      const instructions = await registry.loadSkillInstructions(skill.name);
      if (!instructions) {
        throw new Error(`Skill '${skill.name}' has no instructions`);
      }

      // Remember activation, not another copy of the body already in tool history.
      activeSkills.set(skill.name, { name: skill.name });

      return {
        name: skill.name,
        description: skill.description,
        instructions
      };
    }
  };

  return {
    listSkillsToolInstance: wrapToolWithEmitter(listSkillsTool, 'listSkills', listSkillsTool.execute),
    useSkillToolInstance: wrapToolWithEmitter(useSkillTool, 'useSkill', useSkillTool.execute)
  };
}
