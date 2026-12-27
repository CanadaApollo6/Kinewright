"""Tests for Kinewright's Blender scene driver.

Request checks run anywhere. The rest needs KINEWRIGHT_BLENDER_JAIL, a launcher that takes
$script, $request and $scene, and prints "output <folder>" first. EEVEE also needs
KINEWRIGHT_BLENDER_GPU. Logs and frames stay in KINEWRIGHT_BLENDER_WORK when it is set.
Inside Blender this file writes the scenes it tests.
"""
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import types
import unittest
from unittest.mock import patch
import zlib

try:
    import bpy
except ImportError:
    bpy = None

ROOT = Path(__file__).resolve().parent.parent.parent
DRIVER = ROOT / 'crates/kinewright-project/src/blender/driver.py'
JAIL = os.environ.get('KINEWRIGHT_BLENDER_JAIL')
RENDER = {'action': 'render', 'scripts': False, 'camera': 'Wide', 'start': -1, 'end': 1,
          'width': 64, 'height': 36, 'engine': 'cycles_cpu', 'samples': 2}


def build_scenes():
    import wave

    data = bpy.data

    def new(name):
        bpy.ops.wm.read_factory_settings(use_empty=True)
        scene = bpy.context.scene
        scene.name = name
        scene.render.engine = 'CYCLES'
        scene.cycles.samples = 7
        scene.cycles.use_denoising = False
        scene.render.resolution_x, scene.render.resolution_y = 129, 73
        scene.render.resolution_percentage = 50
        scene.render.fps, scene.render.fps_base = 24, 1.001
        scene.render.film_transparent = True
        scene.frame_start, scene.frame_end = 0, 3
        return scene

    def add(scene, name, value, location=(0, 0, 0)):
        thing = data.objects.new(name, value)
        thing.location = location
        scene.collection.objects.link(thing)
        return thing

    def cube(scene, location=(0, 0, 0)):
        bpy.ops.mesh.primitive_cube_add(size=1, location=location)
        thing = bpy.context.object
        material = data.materials.new('Paint')
        thing.data.materials.append(material)
        nodes = material.node_tree.nodes
        nodes.clear()
        glow, out = nodes.new('ShaderNodeEmission'), nodes.new('ShaderNodeOutputMaterial')
        material.node_tree.links.new(glow.outputs[0], out.inputs[0])
        return thing, material, glow

    def image(material, glow):
        picture = data.images.new('Wood', 4, 4)
        picture.pixels = [0.1, 0.6, 0.2, 1] * 16
        picture.filepath_raw, picture.file_format = '/out/secret dir/wood.png', 'PNG'
        picture.save()
        picture.source = 'FILE'
        node = material.node_tree.nodes.new('ShaderNodeTexImage')
        node.image = picture
        material.node_tree.links.new(node.outputs[0], glow.inputs[0])

    def shot():
        scene = new('Shot')
        thing, material, glow = cube(scene)
        for frame in (-2, 3):
            thing.location.x = frame * 0.3
            thing.keyframe_insert('location', index=0, frame=frame)
            thing.animation_data.action.layers[0].strips[0].channelbags[0].fcurves[0] \
                .keyframe_points[-1].interpolation = 'LINEAR'
        for name, height in (('Wide', 6), ('Close', 3), ('close', 9)):
            add(scene, name, data.cameras.new(name), (0, 0, height))
        scene.camera = data.objects['Wide']
        return scene, thing, material, glow

    def save(name):
        bpy.ops.wm.save_as_mainfile(filepath=f'/out/{name}.blend')

    os.makedirs('/out/secret dir', exist_ok=True)

    scene, thing, material, glow = shot()
    image(material, glow)
    data.images['Wood'].pack()
    data.scenes.new('Other')
    save('basic')

    # The same picture, with every setting that could change the files or the framing.
    scene.timeline_markers.new('Cut', frame=0).camera = data.objects['Close']
    render = scene.render
    render.use_border = render.use_crop_to_border = render.use_multiview = render.use_stamp = True
    render.border_max_x = render.border_max_y = 0.5
    render.pixel_aspect_x = 2
    render.filepath = '/out/scene-####'
    render.image_settings.color_management = 'OVERRIDE'
    render.image_settings.display_settings.display_device = 'Display P3'
    render.image_settings.view_settings.view_transform = 'Standard'
    render.image_settings.media_type = 'VIDEO'
    scene.cycles.time_limit = 0.001
    scene.cycles.use_layer_samples = 'USE'
    scene.view_layers[0].samples = 1
    scene.cycles.samples = 1
    scene.cycles.keyframe_insert('samples', frame=0)
    curve = render.driver_add('use_stamp')
    curve.driver.expression = '1'
    strips = scene.sequence_editor_create().strips
    strips.new_effect(name='Red', type='COLOR', channel=1, frame_start=-5, length=20).color = (1, 0, 0)
    tree = scene.compositing_node_group = data.node_groups.new('Comp', 'CompositorNodeTree')
    tree.interface.new_socket('Image', in_out='OUTPUT', socket_type='NodeSocketColor')
    source, end = tree.nodes.new('CompositorNodeRLayers'), tree.nodes.new('NodeGroupOutput')
    tree.links.new(source.outputs['Image'], end.inputs[0])
    files = tree.nodes.new('CompositorNodeOutputFile')
    files.directory, files.file_name = '/out/', 'extra'
    files.file_output_items.new('RGBA', 'extra')
    tree.links.new(source.outputs['Image'], files.inputs[0])
    save('hostile')

    # Layers of another scene, directly and inside a group.
    scene, *_ = shot()
    other = data.scenes.new('Other')
    tree = scene.compositing_node_group = data.node_groups.new('Comp', 'CompositorNodeTree')
    tree.interface.new_socket('Image', in_out='OUTPUT', socket_type='NodeSocketColor')
    source, end = tree.nodes.new('CompositorNodeRLayers'), tree.nodes.new('NodeGroupOutput')
    tree.links.new(source.outputs['Image'], end.inputs[0])
    source.scene = None
    save('layers-none')
    source.scene = other
    save('layers-other')
    scene.render.use_compositing = False
    save('layers-off')
    scene.render.use_compositing = True
    source.scene = scene
    inner = data.node_groups.new('Inner', 'CompositorNodeTree')
    inner.nodes.new('CompositorNodeRLayers').scene = other
    tree.nodes.new('CompositorNodeGroup').node_tree = inner
    save('layers-group')
    inner.nodes.clear()
    inner.nodes.new('CompositorNodeDefocus').scene = other
    save('layers-defocus')

    scene, thing, material, glow = shot()
    scene.render.film_transparent = False
    scene.view_settings.view_transform = 'Standard'
    world = scene.world = data.worlds.new('Sky')
    world.color = (0.2, 0.2, 0.2)
    save('opaque')

    new('Library')
    data.objects.new('Prop', data.meshes.new('Prop')).use_fake_user = True
    save('prop-library')

    scene, thing, material, glow = shot()
    image(material, glow)
    with wave.open('/out/secret dir/beep.wav', 'wb') as sound:
        sound.setparams((1, 2, 8000, 0, 'NONE', ''))
        sound.writeframes(b'\0\0' * 800)
    add(scene, 'Speaker', data.speakers.new('Speaker')).data.sound = data.sounds.load(
        '/out/secret dir/beep.wav')
    font = next(Path(bpy.utils.system_resource('DATAFILES'), 'fonts').glob('Inter*'))
    text = add(scene, 'Title', data.curves.new('Title', 'FONT'))
    text.data.font = data.fonts.load(str(font))
    with data.libraries.load('/out/prop-library.blend', link=True) as (_, wanted):
        wanted.objects = ['Prop']
    scene.collection.objects.link(wanted.objects[0])
    # None of these read a file, although Blender lists a path for the first two.
    thing.modifiers.new('Sea', 'OCEAN')
    add(scene, 'Hair', data.meshes.new('Hair')).modifiers.new('Hair', 'PARTICLE_SYSTEM')
    data.texts.new('notes.txt').filepath = '//notes.txt'
    save('unpacked')
    bpy.ops.file.pack_all()
    bpy.ops.file.pack_libraries()
    save('packed')

    # File users that cannot be packed, one of which Blender does not list.
    scene, thing, material, glow = shot()
    group = thing.modifiers.new('Nodes', 'NODES').node_group = data.node_groups.new(
        'Import', 'GeometryNodeTree')
    group.nodes.new('GeometryNodeImportOBJ').inputs[0].default_value = '/home/person/mesh\n.obj'
    cloth = thing.modifiers.new('Cloth', 'CLOTH').point_cache
    cloth.use_external = True
    save('caches')
    thing.modifiers.clear()
    cloth = thing.modifiers.new('Cloth', 'CLOTH').point_cache
    cloth.use_disk_cache, cloth.frame_end = True, 3
    save('baked')
    bpy.ops.ptcache.bake_all(bake=True)
    save('baked')
    for index in range(40):
        picture = data.images.new(f'{index}', 4, 4)
        picture.source, picture.filepath, picture.use_fake_user = 'FILE', f'//{index}.png', True
    save('crowded')

    scene, thing, material, glow = shot()
    curve = thing.driver_add('location', 1)
    curve.driver.expression = 'bpy.context.scene.frame_current * 0.1'
    save('driver')
    curve.driver.expression = 'frame * 0.1'
    save('simple')
    thing.driver_remove('location', 1)
    curve = glow.inputs[1].driver_add('default_value')
    curve.driver.expression = 'bpy.context.scene.frame_current'
    save('nested')
    glow.inputs[1].driver_remove('default_value')
    text = data.texts.new('canary.py')
    text.write("print('CANARY')\n")
    save('text')
    text.use_module = True
    save('module')
    text.use_module = False
    scene.render.use_freestyle = True
    style = scene.view_layers[0].freestyle_settings
    style.mode = 'SCRIPT'
    style.modules.new().script = text
    save('freestyle')
    scene.render.use_freestyle = False
    style.modules.remove(style.modules[0])
    material.node_tree.nodes.new('ShaderNodeScript').script = text
    save('osl')

    scene = new('Fall')
    bpy.ops.rigidbody.world_add()
    thing, material, glow = cube(scene)
    bpy.ops.rigidbody.object_add()
    add(scene, 'Wide', data.cameras.new('Wide'), (0, 0, 6)).rotation_euler.x = 0.2
    scene.rigidbody_world.point_cache.frame_start = 0
    scene.rigidbody_world.point_cache.frame_end = 20
    save('physics')
    scene.frame_start = 3
    save('physics-early')
    scene.rigidbody_world.point_cache.frame_start = -200000
    save('physics-far')

    scene, thing, material, glow = shot()
    modifier = thing.modifiers.new('Nodes', 'NODES')
    group = modifier.node_group = data.node_groups.new('Grow', 'GeometryNodeTree')
    for way in ('INPUT', 'OUTPUT'):
        group.interface.new_socket('Geometry', in_out=way, socket_type='NodeSocketGeometry')
    first = group.nodes.new('GeometryNodeSimulationInput')
    last = group.nodes.new('GeometryNodeSimulationOutput')
    first.pair_with_output(last)
    begin, end = group.nodes.new('NodeGroupInput'), group.nodes.new('NodeGroupOutput')
    move = group.nodes.new('GeometryNodeTransform')
    move.inputs['Translation'].default_value = (0, 0.1, 0)
    for source, target in ((begin.outputs[0], first.inputs[0]), (first.outputs[1], move.inputs[0]),
                           (move.outputs[0], last.inputs[1]), (last.outputs[0], end.inputs[0])):
        group.links.new(source, target)
    save('simulation')
    scene.frame_start = 3
    scene.use_custom_simulation_range, scene.simulation_frame_start = True, 0
    save('simulation-early')
    modifier.show_viewport = False
    save('simulation-hidden')
    modifier.show_viewport = True
    scene.use_custom_simulation_range = False
    bake = modifier.bakes[0]
    bake.use_custom_simulation_frame_range, bake.frame_start = True, 0
    save('simulation-early-bake')
    modifier.bake_target = 'DISK'
    save('simulation-disk-empty')
    modifier.bake_directory = '//bakes'
    save('simulation-disk')
    # The folder Blender lists for particles whether or not they use it.
    thing.modifiers.new('Dust', 'PARTICLE_SYSTEM')
    modifier.bake_directory = '//blendcache_scene/'
    save('simulation-disk-shared')
    modifier.bake_directory = ''
    bake.use_custom_path, bake.directory = True, '//blendcache_scene/'
    save('simulation-disk-custom')
    bake.directory = ''
    save('simulation-disk-dust')
    thing.modifiers.new('Smoke', 'FLUID').fluid_type = 'DOMAIN'
    thing.modifiers['Smoke'].domain_settings.cache_directory = '//blendcache_scene/'
    save('fluid')

    # Cloth that renders the same however the viewport hides it.
    def cloth(floor=False):
        scene = new('Drape')
        thing, *_ = cube(scene)
        modifier = thing.modifiers.new('Cloth', 'CLOTH')
        modifier.point_cache.frame_start = 0
        add(scene, 'Wide', data.cameras.new('Wide'), (0, -6, 0)).rotation_euler.x = math.pi / 2
        if floor:
            bpy.ops.mesh.primitive_plane_add(size=6, location=(0, 0, -1.1))
            bpy.context.object.modifiers.new('Hit', 'COLLISION')
        return scene, thing, modifier

    def key(owner, name, *values):
        for frame, value in enumerate(values):
            setattr(owner, name, value)
            owner.keyframe_insert(name, frame=frame * 6)

    cloth()
    save('cloth')
    _, thing, _ = cloth()
    smooth = thing.modifiers.new('Smooth', 'SUBSURF')
    thing.modifiers.move(1, 0)
    smooth.render_levels = smooth.levels = 2
    save('cloth-fine')
    smooth.levels = 1
    save('cloth-coarse')
    key(smooth, 'levels', 0, 1, 1)
    save('cloth-preview-keys')

    def before_cloth(kind, **values):
        scene, thing, _ = cloth()
        modifier = thing.modifiers.new('First', kind)
        thing.modifiers.move(1, 0)
        for name, value in values.items():
            setattr(modifier, name, value)
        return scene, thing, modifier

    for viewport, label in ((4, 'matching'), (2, 'coarse')):
        before_cloth('SCREW', steps=viewport, render_steps=4, angle=0.5)
        save('cloth-screw-' + label)
        before_cloth('OCEAN', viewport_resolution=viewport, resolution=4, spatial_size=1, size=0.3)
        save('cloth-ocean-' + label)

    _, _, smooth = before_cloth('SUBSURF', levels=2, render_levels=2, show_render=False)
    save('cloth-preview-mesh')
    key(smooth, 'show_viewport', True, True)
    save('cloth-preview-mesh-keys')
    _, thing, smooth = before_cloth('SUBSURF', levels=2, render_levels=2)
    key(smooth, 'show_render', False, True)
    save('cloth-switched')
    smooth.keyframe_delete('show_render', frame=0)
    smooth.keyframe_delete('show_render', frame=6)
    smooth.driver_add('show_render').driver.expression = 'frame > 5'
    save('cloth-switched-driver')
    scene, _, smooth = before_cloth('SUBSURF', levels=2, render_levels=3)
    scene.render.use_simplify = True
    scene.render.simplify_subdivision_render = 2
    scene.render.simplify_subdivision = 0
    save('cloth-simplified')
    for frame in (0, 6):
        scene.render.keyframe_insert('simplify_subdivision', frame=frame)
    save('cloth-simplified-keys')
    _, thing, smooth = before_cloth('MULTIRES')
    bpy.context.view_layer.objects.active = thing
    for _ in range(3):
        bpy.ops.object.multires_subdivide(modifier='First', mode='CATMULL_CLARK')
    smooth.levels, smooth.render_levels = 1, 2
    save('cloth-multires')
    before_cloth('SUBSURF', levels=1, render_levels=1)
    save('cloth-low')
    scene, _, smooth = before_cloth('SUBSURF', levels=1)
    for frame, value in ((0, 1), (5, 1), (6, 2)):
        smooth.render_levels = value
        smooth.keyframe_insert('render_levels', frame=frame)
    scene.frame_set(12)
    save('cloth-level-keys')

    # Another cloth hangs below, with a modifier that leaves its own mesh alone.
    for kind in ('COLLISION', 'PARTICLE_SYSTEM'):
        for state, show in (('shown', (True, True)), ('preview', (True, False)),
                            ('off', (False, False))):
            scene, *_ = cloth()
            other, *_ = cube(scene, (0, 0, -1.6))
            modifier = other.modifiers.new('First', kind)
            if kind == 'PARTICLE_SYSTEM':
                dust = other.particle_systems[0].settings
                dust.count, dust.frame_start, dust.frame_end, dust.lifetime = 50, 0, 1, 100
                dust.normal_factor = dust.effector_weights.gravity = 0
                dust.force_field_1.type, dust.force_field_1.strength = 'FORCE', 1
                other.particle_systems[0].point_cache.frame_start = 0
            low = other.modifiers.new('Cloth', 'CLOTH')
            low.point_cache.frame_start = low.settings.effector_weights.gravity = 0
            modifier.show_viewport, modifier.show_render = show
            save(f'push-{kind}-{state}')
    *_, modifier = cloth()
    modifier.show_viewport = False
    save('cloth-modifier')
    _, thing, _ = cloth()
    thing.hide_viewport = True
    save('cloth-object')
    # The floor is off in the viewport and in the render, so showing its collection must not add it.
    scene, thing, _ = cloth(floor=True)
    group = data.collections.new('Set')
    scene.collection.children.link(group)
    for part in (thing, data.objects['Plane']):
        scene.collection.objects.unlink(part)
        group.objects.link(part)
    data.objects['Plane'].hide_render = group.hide_viewport = True
    save('cloth-collection')
    _, thing, modifier = cloth()
    key(modifier, 'show_viewport', False, True)
    thing.driver_add('hide_viewport').driver.expression = '1'
    save('cloth-animated')
    # Shown from frame 6 in both, after it started to fall.
    _, thing, _ = cloth()
    key(thing, 'hide_render', True, False)
    key(thing, 'hide_viewport', True, False)
    save('cloth-late')
    cloth(floor=True)
    save('floor')
    data.objects['Plane'].hide_viewport = True
    save('floor-hidden')
    cloth(floor=True)
    data.objects['Plane'].hide_render = True
    save('floor-unseen')

    scene = new('Bare')
    scene.render.engine = 'BLENDER_WORKBENCH'
    scene.render.fps, scene.render.fps_base = 300, 1
    scene.camera = add(scene, 'Lamp', data.lights.new('Lamp', 'POINT'))
    save('bare')
    for index in range(256):
        add(scene, f'C{index}', data.cameras.new('C'))
    save('cameras-256')
    add(scene, 'Last', data.cameras.new('C'))
    save('cameras-257')

    scene, *_ = shot()
    scene.display_settings.display_device = 'Display P3'
    save('display')
    Path('/out/broken.blend').write_bytes(b'not a scene')
    print('SCENES READY')


def read_png(path):
    """Width, height, depth, colour type, chunk names and rows of RGBA pixels."""
    raw = path.read_bytes()
    assert raw[:8] == b'\x89PNG\r\n\x1a\n'
    at, chunks, packed = 8, [], b''
    while at < len(raw):
        size, kind = struct.unpack('>I4s', raw[at:at + 8])
        body = raw[at + 8:at + 8 + size]
        chunks.append(kind.decode())
        if kind == b'IHDR':
            width, height, depth, colour = struct.unpack('>IIBB', body[:10])
        packed += body if kind == b'IDAT' else b''
        at += size + 12
    data, stride, above, rows = zlib.decompress(packed), width * 8, bytes(width * 8), []
    for y in range(height):
        mode, line = data[y * (stride + 1)], bytearray(data[y * (stride + 1) + 1:][:stride])
        for x in range(stride):
            a, b = line[x - 8] if x > 7 else 0, above[x]
            c = above[x - 8] if x > 7 else 0
            guess = a + b - c
            paeth = min((a, b, c), key=lambda value: abs(guess - value))
            line[x] = line[x] + (0, a, b, (a + b) // 2, paeth)[mode] & 255
        above = bytes(line)
        rows.append(list(struct.iter_unpack('>4H', above)))
    return width, height, depth, colour, chunks, rows


def colour_tags(path):
    return [name for name in read_png(path)[4] if name in ('sRGB', 'gAMA', 'cHRM', 'iCCP', 'cICP')]


def centre(path):
    """Mean column of the opaque pixels."""
    columns = [x for row in read_png(path)[5] for x, pixel in enumerate(row) if pixel[3] > 32767]
    return sum(columns) / len(columns)


class RequestTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.driver = types.ModuleType('driver')
        previous = sys.modules.get('bpy')
        sys.modules['bpy'] = types.ModuleType('bpy')
        try:
            exec(compile(DRIVER.read_text(), DRIVER, 'exec'), cls.driver.__dict__)
        finally:
            del sys.modules['bpy']
            if previous:
                sys.modules['bpy'] = previous

    def test_cached_ocean_is_found_even_when_an_uncached_modifier_uses_the_same_folder(self):
        # Blender cannot bake an ocean in background mode. Supply the two
        # values of its read-only is_cached flag through the public interface.
        obj = types.SimpleNamespace(name='Water', modifiers=[], particle_systems=[])
        data = types.SimpleNamespace(objects=[obj], scenes=[])
        api = types.SimpleNamespace(Object=type(obj), Text=str)
        with patch.object(self.driver, 'bpy', types.SimpleNamespace(data=data, types=api)):
            for folder in ('//blendcache_scene/', '//sea'):
                data.file_path_foreach = lambda visit: visit(obj, folder, None)
                obj.modifiers = [types.SimpleNamespace(type='OCEAN', is_cached=False, filepath=folder)]
                self.assertEqual(self.driver.unpacked_files(), [])
                obj.modifiers.append(types.SimpleNamespace(type='OCEAN', is_cached=True, filepath=folder))
                self.assertEqual(self.driver.unpacked_files(), [folder.strip('/')])

    def test_frame_rates_recover_the_exact_ratio(self):
        def stored(value):
            return struct.unpack('f', struct.pack('f', value))[0]

        for fps, base, expected in (
                (24, 1.001, (24000, 1001)), (30, 1.001, (30000, 1001)), (60, 1.001, (60000, 1001)),
                (24, 1, (24, 1)), (25, 1, (25, 1)), (50, 2, (25, 1)), (25, 2, (25, 2)),
                (24, 24 / 23.976, (2997, 125)), (30, 30 / 29.97, (2997, 100))):
            with self.subTest(fps=fps, base=base):
                self.assertEqual(self.driver.frame_rate(fps, stored(base)), expected)
        for base in (1e-5, 0.333, math.pi, 1e6):
            num, den = self.driver.frame_rate(24, stored(base))
            self.assertAlmostEqual(num / den * stored(base) / 24, 1, places=5)
            self.assertEqual(math.gcd(num, den), 1)

    def test_names_never_carry_a_host_path_or_controls(self):
        for raw, expected in (('/home/person/wood.png', 'wood.png'), ('//cache/', 'cache'),
                              ('C:\\Users\\person\\a.png', 'a.png'), ('a\n\x1b[31m\u202eb', 'a[31mb'),
                              ('//', 'unnamed'), ('x' * 500, 'x' * 80)):
            self.assertEqual(self.driver.file_name(raw), expected)

    def test_requests_are_exact_and_bounded(self):
        check = self.driver.check_request
        check({'action': 'inspect', 'scripts': False})
        for change in ({}, {'scripts': True}, {'width': 8192, 'height': 4096}, {'samples': 4096},
                       {'start': 1, 'end': 100000}, {'engine': 'eevee'}, {'engine': 'cycles_gpu'}):
            check(RENDER | change)
        for bad in ({'action': 'inspect'}, {'action': 'inspect', 'scripts': True}, [], None,
                    {'action': 'inspect', 'scripts': False, 'path': '/out/x'},
                    {'action': 'save', 'scripts': False}):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                check(bad)
        for change in ({'extra': 1}, {'scripts': 0}, {'camera': 1}, {'camera': ''}, {'width': 0},
                       {'width': 8193}, {'width': 8192, 'height': 4097}, {'width': True},
                       {'width': 64.0}, {'samples': 0}, {'samples': 4097}, {'start': 2},
                       {'start': 1, 'end': 100001}, {'end': 1048575}, {'start': -1048575},
                       {'engine': 'BLENDER_WORKBENCH'}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                check(RENDER | change)


@unittest.skipUnless(JAIL, 'KINEWRIGHT_BLENDER_JAIL is not set')
class SceneTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = os.environ.get('KINEWRIGHT_BLENDER_WORK')
        if work is None:
            folder = tempfile.TemporaryDirectory()
            cls.addClassCleanup(folder.cleanup)
            work = folder.name
        cls.work = Path(work).resolve()
        cls.work.mkdir(parents=True, exist_ok=True)
        cls.rendered, cls.count = {}, 0
        code, cls.scenes, log = cls.launch('scenes', __file__)
        assert code == 0 and 'SCENES READY' in log, log

    @classmethod
    def launch(cls, name, script, scene=None, request=None, device='cpu'):
        cls.count += 1
        name = f'{cls.count:02}-{name}'
        env = {key: value for key, value in os.environ.items()
               if key not in ('script', 'scene', 'request')} | {'script': str(script)}
        if request is not None:
            path = cls.work / f'{name}.json'
            path.write_text(json.dumps(request))
            env |= {'request': str(path), 'scene': str(cls.scenes / f'{scene}.blend')}
        run = subprocess.run(
            [JAIL, device, '--python-exit-code', '4', '--python', '/run/driver.py'], cwd=cls.work,
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors='replace')
        (cls.work / f'{name}.log').write_text(run.stdout)
        out = next(line for line in run.stdout.splitlines() if line.startswith('output '))
        return run.returncode, Path(out[7:]), run.stdout

    def succeed(self, scene, request, device='cpu'):
        code, out, log = self.launch(scene, DRIVER, scene, request, device)
        self.assertEqual(code, 0, log)
        self.assertNotIn('CANARY', log)
        return json.loads((out / 'result.json').read_text()), out, log

    def refuse(self, scene, request, reason, device='cpu'):
        code, out, log = self.launch(scene, DRIVER, scene, request, device)
        self.assertEqual(code, 4, log)
        self.assertRegex(log, f'(?m)^kinewright: .*{reason}')
        self.assertEqual(list(out.iterdir()), [])

    def inspect(self, scene):
        return self.succeed(scene, {'action': 'inspect', 'scripts': False})[0]

    def basic(self):
        if 'basic' not in self.rendered:
            self.rendered['basic'] = self.succeed('basic', RENDER)
        return self.rendered['basic']

    def test_inspect_reports_the_default_scene(self):
        self.assertEqual(self.inspect('basic'), {
            'scene': 'Shot', 'cameras': ['Close', 'Wide', 'close'], 'camera': 'Wide',
            'start': 0, 'end': 3, 'fps_num': 24000, 'fps_den': 1001, 'width': 64, 'height': 36,
            'view': 'AgX', 'engine': 'cycles', 'samples': 7, 'scripts': False, 'blocked': False,
            'unpacked': []})

    def test_inspect_reports_what_the_host_must_refuse(self):
        found = self.inspect('bare')
        self.assertEqual((found['cameras'], found['camera'], found['engine'], found['fps_num']),
                         ([], None, 'unsupported', 300))
        self.assertEqual(len(self.inspect('cameras-256')['cameras']), 256)
        self.refuse('cameras-257', {'action': 'inspect', 'scripts': False}, 'too many cameras')
        self.refuse('display', {'action': 'inspect', 'scripts': False}, 'display')

    def test_unpacked_files_are_named_and_refused(self):
        names = self.inspect('unpacked')['unpacked']
        self.assertEqual([name for name in names if not name.startswith('Inter')],
                         ['beep.wav', 'prop-library.blend', 'wood.png'])
        self.assertEqual(len(names), 4)
        self.assertEqual(self.inspect('packed')['unpacked'], [])
        for scene, names in (('caches', ['Cube', 'mesh.obj']), ('baked', ['Cube']),
                             ('simulation', []), ('simulation-disk', ['bakes']),
                             ('simulation-disk-empty', []), ('simulation-disk-dust', []),
                             ('simulation-disk-shared', ['blendcache_scene']),
                             ('simulation-disk-custom', ['blendcache_scene']),
                             ('fluid', ['blendcache_scene'])):
            with self.subTest(scene=scene):
                self.assertEqual(self.inspect(scene)['unpacked'], names)
        self.assertEqual(len(self.inspect('crowded')['unpacked']), 32)
        self.refuse('unpacked', RENDER, 'wood.png')
        self.succeed('packed', RENDER | {'end': -1})

    def test_scripts_are_reported_and_never_run(self):
        for scene, scripts, blocked in (('driver', True, True), ('simple', False, False),
                                        ('nested', True, True), ('text', False, False),
                                        ('module', True, True), ('freestyle', True, True),
                                        ('osl', True, False)):
            with self.subTest(scene=scene):
                found = self.inspect(scene)
                self.assertEqual((found['scripts'], found['blocked']), (scripts, blocked))

    def test_a_render_without_scripts_says_what_it_blocked(self):
        still = RENDER | {'end': -1}
        for scene, blocked in (('driver', True), ('simple', False), ('freestyle', True)):
            with self.subTest(scene=scene):
                self.assertEqual(self.succeed(scene, still)[0], {'frames': 1, 'blocked': blocked})
        self.refuse('osl', still, 'Open Shading Language')

    def test_render_writes_moving_16_bit_rgba_frames(self):
        result, out, log = self.basic()
        self.assertEqual(result, {'frames': 3, 'blocked': False})
        self.assertEqual(sorted(path.name for path in out.iterdir()),
                         ['frame-000000.png', 'frame-000001.png', 'frame-000002.png', 'result.json'])
        self.assertEqual([line for line in log.splitlines() if line.startswith('frame ')],
                         ['frame 1/3', 'frame 2/3', 'frame 3/3'])
        centres = []
        for index in range(3):
            path = out / f'frame-{index:06}.png'
            self.assertEqual(read_png(path)[:4], (64, 36, 16, 6))
            self.assertEqual(colour_tags(path), ['sRGB', 'gAMA', 'cHRM'])
            centres.append(centre(path))
        # The cube moves 0.3 units a frame and is at the centre on scene frame 0.
        self.assertAlmostEqual(centres[1], 31.5, delta=0.5)
        self.assertAlmostEqual(centres[0] + centres[2], 63, delta=1)
        self.assertGreater(centres[2] - centres[1], 2)

    def test_alpha_follows_the_scene(self):
        rows = read_png(self.basic()[1] / 'frame-000001.png')[5]
        red, green, blue, alpha = rows[18][32]
        self.assertEqual((rows[0][0][3], alpha), (0, 65535))
        self.assertGreater(green, 2 * max(red, blue), 'the packed picture is missing')
        out = self.succeed('opaque', RENDER | {'end': -1})[1]
        self.assertEqual({pixel[3] for row in read_png(out / 'frame-000000.png')[5] for pixel in row},
                         {65535})
        # Standard keeps white. AgX would darken it.
        self.assertEqual(self.inspect('opaque')['view'], 'Standard')
        self.assertEqual(read_png(out / 'frame-000000.png')[5][18][24], (65535,) * 4)

    def test_scene_settings_cannot_change_the_output(self):
        result, out, _ = self.succeed('hostile', RENDER)
        self.assertEqual(result, {'frames': 3, 'blocked': False})
        _, plain, _ = self.basic()
        self.assertEqual(sorted(p.name for p in out.iterdir()), sorted(p.name for p in plain.iterdir()))
        for index in range(3):
            name = f'frame-{index:06}.png'
            self.assertEqual(read_png(out / name)[5], read_png(plain / name)[5], name)
            self.assertEqual(colour_tags(out / name), ['sRGB', 'gAMA', 'cHRM'])

    def test_a_time_limit_cannot_cut_the_samples(self):
        still = RENDER | {'end': -1, 'samples': 512}
        frames = [read_png(self.succeed(scene, still)[1] / 'frame-000000.png')[5]
                  for scene in ('basic', 'hostile')]
        self.assertEqual(*frames)

    def test_layers_of_another_scene_are_refused(self):
        for scene in ('layers-other', 'layers-group', 'layers-defocus'):
            with self.subTest(scene=scene):
                self.refuse(scene, RENDER, 'another scene')
        for scene in ('layers-none', 'layers-off'):
            with self.subTest(scene=scene):
                self.succeed(scene, RENDER | {'end': -1})

    def test_the_requested_camera_is_used(self):
        def area(path):
            return sum(pixel[3] > 32767 for row in read_png(path)[5] for pixel in row)

        still = {'start': 0, 'end': 0}
        sizes = [area(self.succeed('hostile', RENDER | still | {'camera': name})[1] / 'frame-000000.png')
                 for name in ('close', 'Wide', 'Close')]
        self.assertEqual(sizes, sorted(set(sizes)))
        self.refuse('basic', RENDER | {'camera': 'CLOSE'}, 'camera')

    def test_a_resumed_render_matches_the_whole_one(self):
        for scene in ('basic', 'physics', 'simulation'):
            with self.subTest(scene=scene):
                whole = self.succeed(scene, RENDER | {'end': 6})[1]
                part = self.succeed(scene, RENDER | {'start': 6, 'end': 6})[1]
                self.assertEqual(read_png(part / 'frame-000000.png')[5],
                                 read_png(whole / 'frame-000007.png')[5])
                self.assertNotEqual(read_png(whole / 'frame-000000.png')[5],
                                    read_png(whole / 'frame-000007.png')[5])

    def test_a_simulation_that_starts_before_the_scene_is_replayed(self):
        for scene in ('physics-early', 'simulation-early', 'simulation-early-bake'):
            with self.subTest(scene=scene):
                whole, late, last = (self.succeed(scene, RENDER | {'start': start, 'end': 6})[1]
                                     for start in (0, 3, 6))
                for out, first in ((late, 3), (last, 6)):
                    for frame in range(first, 7):
                        self.assertEqual(read_png(out / f'frame-{frame - first:06}.png')[5],
                                         read_png(whole / f'frame-{frame:06}.png')[5], (first, frame))
                self.assertNotEqual(read_png(whole / 'frame-000003.png')[5],
                                    read_png(whole / 'frame-000006.png')[5])
        self.refuse('physics-far', RENDER | {'start': 3, 'end': 3}, 'simulation starts')

    def check_simulation(self, scene, expected, first=0):
        """Whole, partial and repeated renders must all show the expected motion."""
        stored = (self.scenes / f'{scene}.blend').read_bytes()
        for start in (0, 5, 12, 12):
            out = self.succeed(scene, RENDER | {'start': start, 'end': 12})[1]
            for frame in range(max(start, first), 13):
                self.assertEqual(read_png(out / f'frame-{frame - start:06}.png')[5], expected[frame],
                                 (start, frame))
        self.assertEqual((self.scenes / f'{scene}.blend').read_bytes(), stored)

    def motion(self, scene):
        out = self.succeed(scene, RENDER | {'start': 0, 'end': 12})[1]
        frames = [read_png(out / f'frame-{frame:06}.png')[5] for frame in range(13)]
        self.assertNotEqual(frames[0], frames[6])
        self.assertNotEqual(frames[6], frames[12])
        return frames

    def test_cloth_hidden_in_the_viewport_moves_in_the_render(self):
        expected = self.motion('cloth')
        for scene in ('cloth-modifier', 'cloth-object', 'cloth-collection'):
            with self.subTest(scene=scene):
                self.check_simulation(scene, expected)

    def test_cloth_uses_render_subdivisions_before_the_simulation(self):
        expected = self.motion('cloth-fine')
        for scene in ('cloth-coarse', 'cloth-preview-keys', 'cloth-simplified',
                      'cloth-simplified-keys', 'cloth-multires'):
            with self.subTest(scene=scene):
                self.check_simulation(scene, expected)

    def test_cloth_uses_the_render_mesh_for_screw_and_ocean(self):
        for modifier in ('screw', 'ocean'):
            with self.subTest(modifier=modifier):
                expected = self.motion(f'cloth-{modifier}-matching')
                self.check_simulation(f'cloth-{modifier}-coarse', expected)

    def test_cloth_ignores_modifiers_that_only_the_viewport_shows(self):
        expected = self.motion('cloth')
        for scene in ('cloth-preview-mesh', 'cloth-preview-mesh-keys'):
            with self.subTest(scene=scene):
                self.check_simulation(scene, expected)

    def test_cloth_follows_animated_render_settings(self):
        for scene, start, end in (('cloth-switched', 'cloth', 'cloth-fine'),
                                  ('cloth-level-keys', 'cloth-low', 'cloth-fine')):
            with self.subTest(scene=scene):
                moved, before, after = (self.motion(name) for name in (scene, start, end))
                self.assertEqual(moved[:6], before[:6])
                self.assertNotEqual(moved[6], before[6])
                # Still falling with the others, not frozen or torn.
                for frame in range(6, 13):
                    rows = [sum(y * (p[3] > 32767) for y, row in enumerate(shot) for p in row)
                            / sum(p[3] > 32767 for row in shot for p in row)
                            for shot in (moved[frame], after[frame])]
                    self.assertAlmostEqual(*rows, delta=1)
                self.check_simulation(scene, moved)
        self.check_simulation('cloth-switched-driver', self.motion('cloth-switched'))

    def test_modifiers_that_only_push_stay_on_before_cloth(self):
        for kind in ('COLLISION', 'PARTICLE_SYSTEM'):
            with self.subTest(kind=kind):
                shown, preview, off = (self.motion(f'push-{kind}-{state}')
                                       for state in ('shown', 'preview', 'off'))
                self.assertNotEqual(shown[12], off[12])
                self.assertEqual(preview, shown)

    def test_animated_viewport_switches_do_not_stop_cloth(self):
        expected = self.motion('cloth')
        for scene, first in (('cloth-animated', 0), ('cloth-late', 6)):
            with self.subTest(scene=scene):
                self.check_simulation(scene, expected, first)

    def test_what_the_render_shows_takes_part_in_the_simulation(self):
        free, floor, unseen = (self.motion(scene) for scene in ('cloth', 'floor', 'floor-unseen'))
        self.assertNotEqual(floor[12], free[12])
        # A floor that only the viewport shows still holds the cloth up.
        self.assertNotEqual(unseen[12], free[12])
        for scene, expected in (('floor-hidden', floor), ('floor-unseen', unseen),
                                ('simulation-hidden', self.motion('simulation-early'))):
            with self.subTest(scene=scene):
                self.check_simulation(scene, expected)

    def test_unsupported_renders_are_refused(self):
        self.refuse('basic', RENDER | {'engine': 'cycles_gpu'}, 'GPU')
        self.refuse('bare', RENDER, 'engine')
        self.refuse('display', RENDER, 'display')
        self.refuse('broken', RENDER, 'format is not supported')

    @unittest.skipUnless(os.environ.get('KINEWRIGHT_BLENDER_GPU'), 'KINEWRIGHT_BLENDER_GPU is not set')
    def test_eevee_renders_moving_transparent_frames(self):
        result, out, _ = self.succeed('hostile', RENDER | {'engine': 'eevee', 'end': 0}, 'gpu')
        self.assertEqual(result, {'frames': 2, 'blocked': False})
        frames = [out / f'frame-{index:06}.png' for index in range(2)]
        self.assertGreater(centre(frames[1]) - centre(frames[0]), 2)
        rows = read_png(frames[1])[5]
        self.assertEqual((rows[0][0][3], rows[18][32][3]), (0, 65535))


if __name__ == '__main__':
    build_scenes() if bpy else unittest.main()
