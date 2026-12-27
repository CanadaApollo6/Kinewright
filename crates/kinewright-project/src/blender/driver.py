"""Inspects or renders the one scene the launcher shares, inside Blender and its jail.

Reads /run/request.json and /run/scene.blend, and writes only to /out. The scene is hostile:
the host must check everything found there. Frame lines on stdout are only a progress hint.
"""
from fractions import Fraction
import json
import re
import struct
import sys

import bpy

LAST_FRAME = 1048574
MAX_FRAMES = 100000
ENGINES = {'CYCLES': 'cycles', 'BLENDER_EEVEE': 'eevee'}
REQUEST = {'action': str, 'scripts': bool}
RENDER = REQUEST | {'camera': str, 'start': int, 'end': int, 'width': int, 'height': int,
                    'engine': str, 'samples': int}


def need(condition, reason):
    if not condition:
        raise ValueError(reason)


def clean(text):
    return ''.join(char for char in text if char.isprintable())


def file_name(path):
    return clean(re.split(r'[/\\]', path.rstrip('/\\'))[-1])[:80] or 'unnamed'


def check_request(request):
    need(isinstance(request, dict), 'invalid request')
    render = request.get('action') == 'render'
    fields = RENDER if render else REQUEST
    need(request.keys() == fields.keys(), 'invalid request fields')
    need(all(type(request[key]) is kind for key, kind in fields.items()), 'invalid request types')
    if not render:
        need(request == {'action': 'inspect', 'scripts': False}, 'invalid action')
        return
    width, height = request['width'], request['height']
    need(1 <= width <= 8192 and 1 <= height <= 8192 and width * height <= 33554432, 'invalid size')
    start, end = request['start'], request['end']
    need(-LAST_FRAME <= start <= end <= LAST_FRAME and end - start < MAX_FRAMES, 'invalid frame range')
    need(1 <= request['samples'] <= 4096, 'invalid samples')
    need(request['engine'] in ('cycles_cpu', 'cycles_gpu', 'eevee'), 'invalid engine')
    need(request['camera'], 'invalid camera')


def frame_rate(fps, base):
    """Blender divides whole frames by a 32-bit float, so find the ratio that float stands for."""
    exact = Fraction(base)
    tries = (exact.limit_denominator(10 ** power) for power in range(6))
    ratio = next((r for r in tries if r and struct.pack('f', r) == struct.pack('f', base)), exact)
    return (fps / ratio).as_integer_ratio()


def node_trees():
    """Trees inside materials, worlds and lights are missing from Blender's list of all data."""
    for block in bpy.data.all_ids:
        tree = block if isinstance(block, bpy.types.NodeTree) else getattr(block, 'node_tree', None)
        if tree:
            yield tree


def physics_caches():
    for scene in bpy.data.scenes:
        if scene.rigidbody_world:
            yield scene, scene.rigidbody_world.point_cache
    for thing in bpy.data.objects:
        for modifier in thing.modifiers:
            if modifier.type in ('CLOTH', 'SOFT_BODY'):
                yield thing, modifier.point_cache
            elif modifier.type == 'DYNAMIC_PAINT' and modifier.canvas_settings:
                for surface in modifier.canvas_settings.canvas_surfaces:
                    yield thing, surface.point_cache
        for particles in thing.particle_systems:
            if particles.settings.type != 'HAIR' or particles.use_hair_dynamics:
                yield thing, particles.point_cache


def simulation_start(scene):
    """The frame to replay from so that every simulation is complete, or None without one."""
    starts = [cache.frame_start for _, cache in physics_caches() if not cache.is_baked]
    for thing in bpy.data.objects:
        for modifier in thing.modifiers:
            for bake in modifier.bakes if modifier.type == 'NODES' else ():
                if bake.use_custom_simulation_frame_range:
                    starts.append(bake.frame_start)
                elif scene.use_custom_simulation_range:
                    starts.append(scene.simulation_frame_start)
                else:
                    starts.append(scene.frame_start)
    return min(starts + [scene.frame_start]) if starts else None


def animation():
    """Every animation curve and driver, with the data it moves and the list that holds it."""
    for action in bpy.data.actions:
        for layer in action.layers:
            for strip in layer.strips:
                for bag in strip.channelbags:
                    owners = bag.slot.users()
                    for curve in bag.fcurves:
                        yield owners, bag.fcurves, curve
    for block in bpy.data.all_ids:
        if getattr(block, 'animation_data', None):
            for curve in block.animation_data.drivers:
                yield [block], block.animation_data.drivers, curve


def enabled(collection, hidden):
    """Objects with no hidden collection above them on at least one path."""
    found = {thing for thing in collection.objects if not hidden(thing)}
    return found.union(*(enabled(child, hidden) for child in collection.children if not hidden(child)))


def simulate_what_renders(scene):
    """Simulations advance only in the viewport, so turn on everything there that the render shows."""
    switches = [(owners, curves, curve) for owners, curves, curve in animation()
                if re.search(r'(^hide|\.show)_(render|viewport)$|\.(render_)?levels$'
                             r'|\.((render_)?steps|(viewport_)?resolution)$'
                             r'|^render\.simplify_subdivision(_render)?$', curve.data_path)]
    animated = {(owner, curve.data_path) for owners, _, curve in switches for owner in owners}

    def unseen(thing):
        return thing.hide_render and (thing, 'hide_render') not in animated

    # Read this first. Showing a collection must not add what was off in both places.
    simulated = enabled(scene.collection, lambda thing: thing.hide_viewport)
    rendered = enabled(scene.collection, unseen)
    active = simulated | rendered
    shown = {(thing, 'hide_viewport') for thing in rendered}
    for collection in bpy.data.collections:
        if not unseen(collection):
            collection.hide_viewport = False
            shown.add((collection, 'hide_viewport'))
    for thing in scene.objects:
        thing.hide_viewport = thing not in active
    modifiers, copies = [], {}
    for thing in bpy.data.objects:
        # An unbaked cloth or soft body needs the same vertices in replay and render, so the
        # modifiers before it copy their render settings. Those after it only change its result.
        before_physics = False
        for modifier in reversed(list(thing.modifiers)):
            path = modifier.path_from_id()
            rendered = modifier.show_render or (thing, f'{path}.show_render') in animated
            # These two leave the vertices alone, but can push other simulations.
            if before_physics and modifier.type not in ('COLLISION', 'PARTICLE_SYSTEM'):
                copies[thing, f'{path}.show_render'] = f'{path}.show_viewport'
                if modifier.type in ('SUBSURF', 'MULTIRES'):
                    copies[thing, f'{path}.render_levels'] = f'{path}.levels'
                    copies[scene, 'render.simplify_subdivision_render'] = 'render.simplify_subdivision'
                elif modifier.type == 'SCREW':
                    copies[thing, f'{path}.render_steps'] = f'{path}.steps'
                elif modifier.type == 'OCEAN':
                    copies[thing, f'{path}.resolution'] = f'{path}.viewport_resolution'
            elif rendered:
                modifiers.append(modifier)
                shown.add((thing, f'{path}.show_viewport'))
            if rendered and modifier.type in ('CLOTH', 'SOFT_BODY'):
                before_physics |= not modifier.point_cache.is_baked
    shown.update((owner, target) for (owner, _), target in copies.items())
    sources = []
    for owners, curves, curve in switches:
        if any((owner, curve.data_path) in shown for owner in owners):
            curves.remove(curve)
        else:
            sources += [(curves, curve, copies[owner, curve.data_path]) for owner in owners
                        if (owner, curve.data_path) in copies][:1]
    for curves, curve, target in sources:
        if curve.driver:
            curves.from_existing(src_driver=curve).data_path = target
        else:
            curves.new_from_fcurve(curve, data_path=target)
    for modifier in modifiers:
        modifier.show_viewport = True
    for (owner, source), target in copies.items():
        holder, name = target.rsplit('.', 1)
        setattr(owner.path_resolve(holder), name, owner.path_resolve(source))


def uses_another_scene(scene):
    """Compositor nodes can render or read a scene that ignores the requested camera and size."""
    trees, seen = [scene.compositing_node_group], set()
    while trees:
        tree = trees.pop()
        if tree and tree not in seen:
            seen.add(tree)
            for node in tree.nodes:
                if getattr(node, 'scene', None) not in (None, scene):
                    return True
                trees.append(getattr(node, 'node_tree', None))
    return False


def chosen_folders():
    """Cache folders set on a modifier, which can have the same name as the default one."""
    for thing in bpy.data.objects:
        for modifier in thing.modifiers:
            if modifier.type == 'NODES':
                yield thing.name, modifier.bake_directory
                for bake in modifier.bakes:
                    yield thing.name, bake.directory
            elif modifier.type == 'FLUID' and modifier.domain_settings:
                yield thing.name, modifier.domain_settings.cache_directory
            elif modifier.type == 'OCEAN' and modifier.is_cached:
                yield thing.name, modifier.filepath


def unpacked_files():
    names, chosen = set(), set(chosen_folders())
    unused = {(thing.name, modifier.filepath) for thing in bpy.data.objects
              for modifier in thing.modifiers if modifier.type == 'OCEAN' and not modifier.is_cached}

    def visit(owner, path, _):
        # Text is stored in the scene, and particles list a cache folder whether or not they use it.
        thing = isinstance(owner, bpy.types.Object)
        if not (isinstance(owner, bpy.types.Text) or thing and (owner.name, path) not in chosen and (
                path == '//blendcache_scene/' or (owner.name, path) in unused)):
            names.add(file_name(path))

    bpy.data.file_path_foreach(visit)
    # Blender does not list physics caches kept in files.
    for owner, cache in physics_caches():
        if cache.use_external or cache.use_disk_cache and cache.is_baked:
            names.add(file_name(owner.name))
    return sorted(names)[:32]


def shader_scripts():
    return any(node.bl_idname == 'ShaderNodeScript' for tree in node_trees() for node in tree.nodes) \
        or any(camera.type == 'CUSTOM' for camera in bpy.data.cameras)


def freestyle_scripts():
    return any(scene.render.use_freestyle and layer.use_freestyle
               and layer.freestyle_settings.mode == 'SCRIPT'
               for scene in bpy.data.scenes for layer in scene.view_layers)


def has_scripts():
    animated = [block.animation_data for block in (*bpy.data.all_ids, *node_trees())
                if getattr(block, 'animation_data', None)]
    return any(text.use_module for text in bpy.data.texts) or shader_scripts() or freestyle_scripts() \
        or any(curve.driver.type == 'SCRIPTED' and not curve.driver.is_simple_expression
               for data in animated for curve in data.drivers)


def inspect(scene, _):
    cameras = sorted({thing.name for thing in scene.objects if thing.type == 'CAMERA'})
    need(len(cameras) <= 256, 'too many cameras')
    render = scene.render
    num, den = frame_rate(render.fps, render.fps_base)
    engine = ENGINES.get(render.engine, 'unsupported')
    samples = scene.cycles.samples if engine == 'cycles' else scene.eevee.taa_render_samples
    blocked = bpy.app.autoexec_fail
    return {
        'scene': scene.name,
        'cameras': cameras,
        'camera': scene.camera.name if scene.camera and scene.camera.name in cameras else None,
        'start': scene.frame_start,
        'end': scene.frame_end,
        'fps_num': num,
        'fps_den': den,
        'width': render.resolution_x * render.resolution_percentage // 100,
        'height': render.resolution_y * render.resolution_percentage // 100,
        'view': scene.view_settings.view_transform,
        'engine': engine,
        'samples': min(max(samples, 1), 4096),
        'scripts': has_scripts() or blocked,
        'blocked': blocked,
        'unpacked': unpacked_files(),
    }


def enable_gpu():
    preferences = bpy.context.preferences.addons['cycles'].preferences
    for kind in ('OPTIX', 'CUDA', 'HIP', 'ONEAPI'):
        try:
            preferences.compute_device_type = kind
        except TypeError:
            continue
        devices = preferences.get_devices_for_type(kind)
        for device in devices:
            device.use = device.type == kind
        if any(device.use for device in devices):
            return
    raise ValueError('no GPU that Cycles supports')


def output_settings(scene, request):
    """Everything that decides which files appear and what shape they have."""
    cycles = request['engine'] != 'eevee'
    settings = {
        'render.engine': 'CYCLES' if cycles else 'BLENDER_EEVEE',
        'render.resolution_x': request['width'],
        'render.resolution_y': request['height'],
        'render.resolution_percentage': 100,
        'render.pixel_aspect_x': 1,
        'render.pixel_aspect_y': 1,
        'render.use_border': False,
        'render.use_crop_to_border': False,
        'render.use_multiview': False,
        'render.use_sequencer': False,
        'render.use_compositing': scene.render.use_compositing,
        'render.use_stamp': False,
        'render.use_overwrite': True,
        'render.use_file_extension': True,
        'render.image_settings.media_type': 'IMAGE',
        'render.image_settings.file_format': 'PNG',
        'render.image_settings.color_mode': 'RGBA',
        'render.image_settings.color_depth': '16',
        'render.image_settings.compression': 15,
        'render.image_settings.color_management': 'FOLLOW_SCENE',
        'display_settings.display_device': 'sRGB',
        'view_settings.view_transform': scene.view_settings.view_transform,
    }
    if cycles:
        settings |= {
            'cycles.device': 'GPU' if request['engine'] == 'cycles_gpu' else 'CPU',
            'cycles.samples': request['samples'],
            'cycles.use_layer_samples': 'IGNORE',
            'cycles.use_sample_subset': False,
            'cycles.time_limit': 0,
        }
    else:
        settings['eevee.taa_render_samples'] = request['samples']
    if request['engine'] == 'cycles_cpu':
        settings['render.compositor_device'] = 'CPU'
    return settings


def drop_animation(scene, paths):
    for action in bpy.data.actions:
        for layer in action.layers:
            for strip in layer.strips:
                for bag in strip.channelbags:
                    for curve in [curve for curve in bag.fcurves if curve.data_path in paths]:
                        bag.fcurves.remove(curve)
    if scene.animation_data:
        drivers = scene.animation_data.drivers
        for curve in [curve for curve in drivers if curve.data_path in paths]:
            drivers.remove(curve)


def render(scene, request):
    need(scene.render.engine in ENGINES, 'unsupported render engine')
    cameras = [thing for thing in scene.objects
               if thing.type == 'CAMERA' and thing.name == request['camera']]
    need(len(cameras) == 1, 'camera is not in the scene')
    num, den = frame_rate(scene.render.fps, scene.render.fps_base)
    need(den <= num <= 240 * den and num <= 1000000 and den <= 100000, 'unsupported frame rate')
    unpacked = unpacked_files()
    need(not unpacked, 'unpacked files: ' + ', '.join(unpacked))
    need(request['scripts'] or not shader_scripts(), 'Open Shading Language needs scripts')
    need(not scene.render.use_compositing or not uses_another_scene(scene),
         'the compositor uses another scene')
    start, end = request['start'], request['end']
    first = simulation_start(scene)
    need(first is None or start - first <= MAX_FRAMES, 'the simulation starts too long before')
    if request['engine'] == 'cycles_gpu':
        enable_gpu()

    settings = output_settings(scene, request)
    drop_animation(scene, settings)
    for path, value in settings.items():
        owner, name = path.rsplit('.', 1)
        setattr(scene.path_resolve(owner), name, value)
    for marker in scene.timeline_markers:
        marker.camera = None
    scene.camera = cameras[0]
    for tree in node_trees():
        for node in [node for node in tree.nodes if node.bl_idname == 'CompositorNodeOutputFile']:
            tree.nodes.remove(node)

    count = end - start + 1
    header = struct.pack('>8sI4sIIBB', b'\x89PNG\r\n\x1a\n', 13, b'IHDR',
                         request['width'], request['height'], 16, 6)
    # Moving bodies depend on every earlier frame, so a render that starts late replays them.
    if first is not None:
        simulate_what_renders(scene)
        for frame in range(first, start):
            scene.frame_set(frame)
    for index in range(count):
        scene.frame_set(start + index)
        path = f'/out/frame-{index:06}.png'
        scene.render.filepath = path
        need(bpy.ops.render.render(write_still=True) == {'FINISHED'}, 'render stopped')
        with open(path, 'rb') as frame:
            need(frame.read(len(header)) == header, 'wrong frame format')
        print(f'frame {index + 1}/{count}', flush=True)
    return {'frames': count, 'blocked': bpy.app.autoexec_fail}


def main():
    with open('/run/request.json', encoding='utf-8') as file:
        request = json.load(file)
    check_request(request)
    bpy.ops.wm.open_mainfile(filepath='/run/scene.blend', load_ui=False,
                             use_scripts=request['scripts'])
    scene = bpy.context.scene
    need(scene.display_settings.display_device == 'sRGB', 'unsupported display')
    result = (render if request['action'] == 'render' else inspect)(scene, request)
    text = json.dumps(result, ensure_ascii=False).encode()
    with open('/out/result.json', 'xb') as file:
        file.write(text)


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print('kinewright:', clean(str(error))[:400], file=sys.stderr, flush=True)
        raise
